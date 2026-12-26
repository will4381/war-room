//! A disposable Alchemy Worker and a loopback routine. Run after scripts/worker.sh build:
//! cargo test -p war-cli --features insecure-loopback --test hosted -- --ignored
#![cfg(all(unix, feature = "insecure-loopback"))]

use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use war_client::new_id;

fn until<T>(seconds: u64, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let limit = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < limit, "timed out waiting for {what}");
        sleep(Duration::from_millis(100));
    }
}

struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_some() {
            return;
        }
        // Give Alchemy time to stop its own workerd process.
        let _ = Command::new("kill").arg(self.0.id().to_string()).status();
        for _ in 0..200 {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            sleep(Duration::from_millis(100));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Test {
    dir: TempDir,
    port: u16,
    receiver: TcpListener,
    token: String,
    passphrase: String,
}

impl Test {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["tmp", "home", "state"] {
            fs::create_dir(dir.path().join(folder)).unwrap();
        }
        fs::copy(env!("CARGO_BIN_EXE_war"), dir.path().join("war")).unwrap();
        let receiver = TcpListener::bind("127.0.0.1:0").unwrap();
        receiver.set_nonblocking(true).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let test = Self {
            dir,
            port,
            receiver,
            token: new_id(),
            passphrase: new_id(),
        };
        let (_, report) = test.invoke(&["doctor"]);
        assert_eq!(
            report["error"]["details"]["development_build"], true,
            "refusing to use the OS keychain"
        );
        test
    }

    fn worker(&self, binding: Option<&Value>) -> Worker {
        let dir = self.dir.path();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let log = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("worker.log"))
            .unwrap();
        let mut cmd = Command::new(root.join("scripts/worker.sh"));
        cmd.args(["dev", "--no-input"])
            .current_dir(root)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", dir.join("home"))
            .env("TMPDIR", dir.join("tmp"))
            .env("WAR_DEV_STATE", dir.join("state"))
            .env("WAR_DEV_PORT", self.port.to_string())
            .env("WAR_SKIP_BUILD", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        if let Some(secret) = binding {
            cmd.env("WAR_WEBHOOKS", secret.to_string())
                .env("ALCHEMY_STATE_PASSPHRASE", &self.passphrase);
        }
        let mut server = Worker(cmd.spawn().unwrap());
        until(90, "the local Worker", || {
            assert!(
                server.0.try_wait().unwrap().is_none(),
                "Worker stopped. Build with scripts/worker.sh build first"
            );
            Command::new("curl")
                .args(["-q", "--noproxy", "*", "-fs", "--max-time", "2"])
                .arg(format!("http://127.0.0.1:{}/health", self.port))
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success()
                .then_some(())
        });
        server
    }

    fn invoke(&self, args: &[&str]) -> (i32, Value) {
        let dir = self.dir.path();
        let output = Command::new(dir.join("war"))
            .env_clear()
            .env("HOME", dir.join("home"))
            .env("WAR_CONFIG_DIR", dir.join("config"))
            .env("WAR_DEV_KEYSTORE", dir.join("keys"))
            .env("WAR_ENDPOINT", format!("ws://127.0.0.1:{}", self.port))
            .args(["--json", "--timeout", "20s"])
            .args(args)
            .output()
            .unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains(&self.token));
        }
        let bytes = if output.status.success() {
            output.stdout
        } else {
            output.stderr
        };
        (
            output.status.code().unwrap(),
            serde_json::from_slice(&bytes).unwrap(),
        )
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (status, mut response) = self.invoke(args);
        assert_eq!(status, 0, "{args:?} {response}");
        response["data"].take()
    }

    fn routine(&self, args: &[&str]) -> Value {
        self.ok(&[&["--profile=grok"][..], args].concat())
    }

    fn run(&self) -> Value {
        self.ok(&["agent", "runs", "--all"])["runs"][0].take()
    }

    fn receive(&self, seconds: u64, redirect: bool) -> Value {
        let (socket, _) = until(seconds, "the webhook", || self.receiver.accept().ok());
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(request.read_line(&mut headers).unwrap() > 0 && headers.len() < 16384);
        }
        assert!(
            headers.starts_with("POST /routine HTTP/1.1\r\n"),
            "wrong path or redirect followed"
        );
        let header = |name: &str| {
            headers
                .lines()
                .filter_map(|s| s.split_once(':'))
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim())
                .unwrap()
        };
        assert!(header("authorization") == format!("Bearer {}", self.token));
        let len = header("content-length").parse::<usize>().unwrap();
        assert!(len < 2048);
        let mut data = vec![0; len];
        request.read_exact(&mut data).unwrap();
        let body: Value = serde_json::from_slice(&data).unwrap();
        let status = if redirect {
            format!(
                "307 Temporary Redirect\r\nLocation: http://{}/redirect",
                self.receiver.local_addr().unwrap()
            )
        } else {
            "200 OK".to_string()
        };
        write!(
            request.get_mut(),
            "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        body
    }

    fn after_delivery(&self, expected: &str) -> Value {
        until(8, expected, || {
            let r = self.run();
            assert_eq!(r["status"], "queued");
            assert_eq!(r["attempts"], 0);
            (r["wake"]["state"] == expected).then_some(r)
        })
    }
}

#[test]
#[ignore = "runs and restarts an isolated Alchemy Worker and waits for a real alarm"]
fn hosted_delivery_survives_restart_and_only_the_agent_can_start_work() {
    let t = Test::new();
    let (workspace, member, agent) = {
        let _server = t.worker(None);
        t.ok(&["init"]);
        t.ok(&["workspace", "create", "Test", "--as", "Alex"]);
        let status = t.ok(&["status"]);
        t.ok(&["agent", "create", "grok"]);
        (
            status["workspace"]["id"].clone(),
            status["me"]["member_id"].clone(),
            t.routine(&["status"])["me"]["identity_id"].clone(),
        )
    };
    let binding = json!([{"workspace":workspace,"member":member,"agent":agent,"alias":"grok",
        "url":format!("http://{}/routine",t.receiver.local_addr().unwrap()),"token":t.token}]);
    let first = {
        let _server = t.worker(Some(&binding));
        t.ok(&[
            "agent",
            "capabilities",
            "grok",
            "--enable",
            "--webhook",
            "grok",
            "--category",
            "work,question",
        ]);
        t.ok(&[
            "create",
            "Private task",
            "--assignee",
            "grok",
            "--body",
            "Private instructions",
        ]);
        let message = t.receive(30, true);
        let run = t.after_delivery("failed");
        assert!(message["delivery_id"].is_string());
        assert_eq!(
            message,
            json!({"type":"war.activation","version":1,"workspace_id":workspace,
            "agent_id":agent,"run_id":run["id"],"delivery_id":message["delivery_id"]})
        );
        message
    };

    // The persisted alarm must be enough to retry without any WebSocket connected.
    let server = t.worker(Some(&binding));
    assert_eq!(t.receive(115, false), first);
    let run = t.after_delivery("accepted");
    let id = run["id"].as_str().unwrap();
    t.routine(&[
        "agent",
        "host",
        "register",
        "--id",
        "routine",
        "--adapter",
        "grok",
        "--model",
        "simulated",
        "--label",
        "test",
    ]);
    let operator = t.ok(&["agent", "capabilities", "grok"]);
    assert_eq!(operator["hosts"][0]["model"], "simulated");
    t.routine(&["agent", "host", "poll"]);
    let lease = t.routine(&["agent", "host", "reserve", "routine", id]);
    assert_eq!(lease["run_id"], id);
    let duplicate = t.invoke(&["--profile=grok", "agent", "host", "reserve", "routine", id]);
    assert!(matches!(duplicate.0, 3 | 5));
    let reservation = lease["reservation_id"].as_str().unwrap();
    t.routine(&["agent", "host", "start", id, reservation]);
    assert_eq!(t.run()["status"], "running");
    t.routine(&[
        "agent",
        "host",
        "heartbeat",
        "routine",
        "--running",
        &format!("{id}:{reservation}"),
    ]);
    assert_eq!(t.routine(&["task", "1"])["task"]["title"], "Private task");
    t.routine(&[
        "submit",
        "1",
        "Routine result",
        "--claim",
        lease["claim_id"].as_str().unwrap(),
    ]);
    t.routine(&[
        "agent",
        "host",
        "finish",
        id,
        reservation,
        "--outcome",
        "succeeded",
    ]);
    let done = t.run();
    assert_eq!(done["status"], "succeeded");
    assert_eq!(done["attempts"], 1);
    assert!(t.ok(&["task", "1"]).to_string().contains("Routine result"));

    // A one-shot host must not suppress the next webhook while its presence is fresh.
    t.ok(&["create", "Immediate follow-up", "--assignee", "grok"]);
    assert_ne!(t.receive(10, false)["run_id"], id);
    t.after_delivery("accepted");
    drop(server);
    assert!(
        !fs::read_to_string(t.dir.path().join("worker.log"))
            .unwrap()
            .contains(&t.token)
    );
}
