#!/bin/zsh -f
# Measures one real war-desktop process on this Mac. Opens the app. Nothing leaves the machine. See docs/performance.md.
#
#   scripts/measure.sh launch RUNS BIN [ARG…]   measure build: spawn, first frame, loaded frame
#   scripts/measure.sh frames SECS BIN [ARG…]   measure build: forced full redraws, with CPU and GPU time
#   scripts/measure.sh manual BIN [ARG…]        measure build: you use the app, then quit it with Cmd-Q
#   scripts/measure.sh idle SECS BIN [ARG…]     normal build: CPU, GPU and memory with nothing happening
#   scripts/measure.sh sample SECS PID          the same counters for an app that is already running
#   scripts/measure.sh report FILE              prints a saved frame file again
#   scripts/measure.sh selftest                 checks the arithmetic; opens nothing
setopt no_unset pipe_fail
zmodload zsh/datetime
die() { print -u2 "measure: $*"; exit 1 }
number() { [[ $1 == <1-> ]] || die "expected a positive whole number, not '$1'" }
mode= pid= file=
trap '[[ -z $pid ]] || kill $pid 2>/dev/null; [[ $mode == (frames|manual) ]] || rm -f $file' EXIT
trap 'exit 130' INT TERM

# What has to be equal before two results can be compared.
conditions() {
  local workload=live
  [[ " $* " == *" --demo"* ]] && workload="DEMO FIXTURE, not production"
  print "machine   $(sysctl -n machdep.cpu.brand_string), macOS $(sw_vers -productVersion)"
  print "power     $(pmset -g batt | sed -n "1s/.*'\(.*\)'.*/\1/p"), low power mode $(pmset -g | awk '$1=="lowpowermode"{v=$2} END{print v+0}')"
  print "load      $(sysctl -n vm.loadavg) on $(sysctl -n hw.ncpu) cores"
  print "binary    $(stat -f %z $bin) bytes, sha256 $(shasum -a 256 $bin | cut -c1-12)"
  print "workload  $workload; arguments: ${*:-none}"
  [[ $bin != */debug/* ]] || print "WARNING   debug build"
  pmset -g | grep -q 'lowpowermode *1' && print "WARNING   low power mode: GPUI limits itself to 30 fps"
  print
}

# `exec` keeps the PID, so $! is the app itself.
start() {
  [[ -x $bin ]] || die "$bin is not a program"
  pgrep -xq "war-desktop|${bin:t}" && die "war-desktop is already running; quit it first"
  WAR_MEASURE_T0=$EPOCHREALTIME $bin "$@" &
  pid=$!
}
finish() {
  wait $pid; local code=$?; pid=
  [[ -s $file ]] || die "no frame file (exit code $code). Is this a build with --features measure?"
}

# wall s, main thread CPU s, process CPU s, GPU ns. The first row of `ps -M` is the main thread.
counters() {
  local main all gpu
  main=$(ps -M -p $1 | awk 'NR==2 {split($7,s,":"); split($8,u,":"); print s[1]*60+s[2]+u[1]*60+u[2]}')
  all=$(ps -o time= -p $1 | awk '{n=split($1,t,":"); for(i=1;i<=n;i++) s=s*60+t[i]; print s}')
  [[ -n $main && -n $all ]] || die "process $1 is gone"
  gpu=$(ioreg -r -c AGXDeviceUserClient -d1 -l | awk -v me="\"pid $1," '
    /\+-o/ {use=""} /"AppUsage"/ {use=$0}
    /"IOUserClientCreator"/ && index($0,me) {while (match(use,/"accumulatedGPUTime"=[0-9]+/)) {
      s+=substr(use,RSTART+21,RLENGTH-21); use=substr(use,RSTART+RLENGTH)}}
    END {printf "%.0f", s}')
  print $EPOCHREALTIME $main $all $gpu
}
# Sets `gpu` to ms per second.
sample() {
  local before after switches
  before=$(counters $1) || exit 1
  switches=$(top -l 2 -s $2 -pid $1 -stats pid,csw,mem | awk -v p=$1 '$1==p {gsub(/[+-]/,""); n++; c[n]=$2; m=$3} END{print c[2]-c[1], m}')
  after=$(counters $1) || exit 1
  gpu=$(print $before $after | awk '{printf "%.3f", ($8-$4)/1e6/($5-$1)}')
  print $before $after $switches | awk -v s=$2 '{t=$5-$1
    printf "over %.1f s\n  main thread CPU   %8.2f ms/s\n  process CPU       %8.2f ms/s (%.2f%% of one core)\n", t, ($6-$2)*1e3/t, ($7-$3)*1e3/t, ($7-$3)*100/t
    printf "  GPU, estimated    %8.2f ms/s\n  context switches  %8.1f /s\n  memory footprint  %8s\n", ($8-$4)/1e6/t, $9/s, $10}'
}

quantiles() {
  sort -n | awk -v name=$1 'function q(p, i) {i=int(p*NR); if (i<p*NR) i++; return v[i]} {v[NR]=$1}
    END {if (NR) printf "  %-22s p50 %7.2f  p95 %7.2f  p99 %7.2f  max %7.2f ms\n", name, q(.5), q(.95), q(.99), v[NR]
         else printf "  %-22s no samples\n", name}'
}
# "main first loaded" in ms since the spawn. A frame counts when it was submitted after `loaded` was drawn.
times() {
  awk -F'\t' '$1=="main"{m=$2} $1=="loaded"{l=$2} $1=="frame"{if(f=="")f=$2; if(l!=""&&lf==""&&$2>=l)lf=$2}
    END{print m, (f==""?"-":f), (lf==""?"-":lf)}' $1
}
report() {
  local t=($(times $1)) busy column name
  print "ms since spawn: main $t[1], first frame submitted $t[2], loaded frame submitted $t[3]"
  [[ $t[3] != - ]] || die "the workspace never loaded, so there is nothing more to report"
  awk -F'\t' -v loaded=$t[3] '$1=="redraw"{r=$2} $1=="frame"&&r&&$2>loaded+2000&&$2<r{n++}
    END{if(r) printf "drawn at rest: %d frames in %.1f s\n", n, (r-loaded-2000)/1e3}' $1
  busy=$(awk -F'\t' -v from=$t[3] '$1=="redraw"{from=$2} $1=="frame"&&$2>from' $1)
  print -r -- $busy | awk -F'\t' -v gpu=${2:-} '$1=="frame"{n++; if(n==1)a=$2; b=$2; late+=$6; if($5=="-")u++; r=$7}
    END{if(n<2){print "activity: no frames"; exit} s=(b-a)/1e3
      printf "activity: %d frames in %.1f s, %.1f fps, display %.1f Hz; %d late, %d not judged\n", n, s, (n-1)/s, r?1e3/r:0, late, u
      if(gpu!="") printf "  GPU, estimated         %.2f ms per frame\n", gpu*s/(n-1)}'
  for column name in 5 'work until submitted' 3 'draw (UI thread)' 8 '  render and layout' 9 '  prepaint' 10 '  paint' 4 'submit (may wait)'; do
    print -r -- $busy | awk -F'\t' -v c=$column '$1=="frame"&&$c!="-"{print $c}' | quantiles $name
  done
  awk -F'\t' '$1=="input"{printf "  %-22s p50 %7.2f  p95 %7.2f  max %7.2f ms, %d frames\n", "input until submitted", $3, $4, $5, $2}' $1
}

[[ $# -gt 0 ]] || { sed -n '2,11s/^# \{0,1\}//p' $0; exit 2 }
mode=$1; shift
file=$(mktemp -t war-measure) || exit 1
case $mode in
  launch)
    [[ $# -ge 2 ]] || die "launch RUNS BIN [ARG…]"
    runs=$1 bin=$2; shift 2; number $runs
    conditions "$@"
    export WAR_MEASURE=$file WAR_MEASURE_REDRAW=0
    print "run      main     first    loaded   (ms since spawn)"
    all=()
    for run in {1..$runs}; do
      : > $file; start "$@"; finish
      t=($(times $file)); all+=("$t")
      printf '%3d %9s %9s %9s\n' $run $t
    done
    # The first run also pays for code signing checks and reading from disk.
    if (( runs > 1 )); then
      for column name in 1 main 2 'first frame' 3 'loaded frame'; do
        print -l -- ${all[2,-1]} | awk -v c=$column '$c!="-"{print $c}' | quantiles "$name, run 2+"
      done
    fi ;;
  frames)
    [[ $# -ge 2 ]] || die "frames SECS BIN [ARG…]"
    seconds=$1 bin=$2; shift 2; number $seconds
    (( seconds >= 10 )) || die "frames needs at least 10 seconds"
    conditions "$@"
    export WAR_MEASURE=$file WAR_MEASURE_REDRAW=$seconds
    start "$@"
    sleep 7 # `SETTLE` in measure.rs and a moment for the launch. The sample has to end before the app does.
    sample $pid $((seconds - 6)); finish; print
    report $file $gpu; print "\nframes: $file" ;;
  manual)
    [[ $# -ge 1 ]] || die "manual BIN [ARG…]"
    bin=$1; shift
    conditions "$@"
    export WAR_MEASURE=$file; unset WAR_MEASURE_REDRAW
    start "$@"; finish
    report $file; print "\nframes: $file" ;;
  idle)
    [[ $# -ge 2 ]] || die "idle SECS BIN [ARG…]"
    seconds=$1 bin=$2; shift 2; number $seconds
    conditions "$@"
    start "$@"
    sleep 15
    sample $pid $seconds ;;
  sample) [[ $# = 2 ]] || die "sample SECS PID"; number $1; number $2; sample $2 $1 ;;
  report) [[ $# = 1 && -r $1 ]] || die "report FILE"; report $1 ;;
  selftest)
    {
      print "main\t10\nloaded\t200\nredraw\t5000"
      print "frame\t100\t9\t1\t-\t-\t10\t1\t1\t1\nframe\t201\t9\t1\t9\t0\t10\t1\t1\t1\nframe\t3000\t9\t1\t9\t0\t10\t1\t1\t1"
      for i in {1..100}; do print "frame\t$((5000 + i * 10))\t$i\t1\t$i\t$((i > 90))\t10\t1\t1\t1"; done
    } > $file
    out=$(report $file 50)
    for want in 'main 10, first frame submitted 100, loaded frame submitted 201' 'at rest: 1 frames in 2.8 s' \
      '100 frames in 1.0 s, 100.0 fps, display 100.0 Hz; 10 late, 0 not judged' '0.50 ms per frame' \
      'p50   50.00  p95   95.00  p99   99.00  max  100.00'; do
      [[ $out == *$want* ]] || die "selftest: '$want' is not in:"$'\n'$out
    done
    print ok ;;
  *) die "unknown command '$mode'" ;;
esac
