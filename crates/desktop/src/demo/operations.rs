//! Only available in an explicitly selected, in-memory demo. All assignments,
//! decisions and reports pass through the same core as their live counterparts.

use super::*;
use war_core::{
    intel, ops,
    strategy::{self as s, Action as Plan},
};

fn plan(action: Plan) -> Command {
    Command::Strategy(Box::new(action))
}
fn control(action: ops::Action) -> Command {
    Command::Ops(Box::new(action))
}

pub(super) const BENCHMARK: &str = "Measure retrieval at the context limit";

pub(super) fn server(will: &PublicIdentity) -> Server {
    let mut lab = Lab::new(now());
    tell(&mut lab, will);
    let alex = key('a');
    let scout = key('s');
    let atlas = key('t');
    let project = lab
        .state
        .projects
        .values()
        .find(|p| p.name == "Long-context evaluation")
        .map(|p| p.id.clone())
        .expect("the evaluation project");
    let member = |key: &PublicIdentity| lab.state.identities[&key.id].actor().as_target();
    let (owner, colleague, engineer, analyst) =
        (member(will), member(&alex), member(&atlas), member(&scout));
    let objective =
        |title: &str, outcome: &str, criterion: &str, parent: Option<Id>, after: Option<Id>| {
            plan(Plan::CreateObjective(s::ObjectiveDraft {
                title: title.into(),
                outcome: outcome.into(),
                criteria: vec![criterion.into()],
                parent,
                project_id: Some(project.clone()),
                responsible: vec![owner.clone(), colleague.clone()],
                depends_on: after
                    .into_iter()
                    .map(|id| s::Dependency {
                        on: s::Node::Objective(id),
                        optional: false,
                    })
                    .collect(),
                ..Default::default()
            }))
        };
    let root = lab.run(
        will,
        0,
        objective(
            "Publish the benchmark",
            "A lab can reproduce the one-million-token benchmark.",
            "An independent lab reproduced the result",
            None,
            None,
        ),
    );
    let corpus = lab.run(
        will,
        0,
        objective(
            "Freeze the dataset",
            "Every run starts with identical inputs.",
            "The manifest matches every shard",
            Some(root.clone()),
            None,
        ),
    );
    let measure = lab.run(
        will,
        0,
        objective(
            "Validate retrieval",
            "Know where accuracy starts to fall.",
            "Each context size has three runs",
            Some(root.clone()),
            Some(corpus.clone()),
        ),
    );
    let review = lab.run(
        will,
        0,
        objective(
            "Compare baselines",
            "Explain the gap between models.",
            "The baseline and candidate use the same samples",
            Some(root.clone()),
            Some(measure.clone()),
        ),
    );
    let licensing = lab.run(
        will,
        0,
        objective(
            "Clear the licenses",
            "Release terms are known for every source.",
            "The data owner signed off",
            Some(root.clone()),
            None,
        ),
    );
    lab.run(
        will,
        0,
        plan(Plan::ReportBlocker {
            objective_id: licensing.clone(),
            task_id: None,
            note: "Waiting for the source license".into(),
        }),
    );
    let result = lab.run(
        will,
        0,
        objective(
            "Release the report",
            "The paper and data are available together.",
            "A second reader verified the release",
            Some(root.clone()),
            Some(review),
        ),
    );
    lab.run(
        will,
        0,
        plan(Plan::AddDependency {
            of: s::Node::Objective(result.clone()),
            on: s::Node::Objective(licensing),
            optional: false,
        }),
    );
    let proof = lab
        .state
        .tasks
        .values()
        .find(|t| t.status == war_core::TaskStatus::Done)
        .map(|t| t.id.clone())
        .expect("a finished benchmark");
    let criterion = lab.state.strategy.objectives[&corpus].criteria[0].id;
    lab.run(
        will,
        0,
        plan(Plan::ProveCriterion {
            objective_id: corpus.clone(),
            criterion,
            note: "Inputs checked".into(),
            evidence: vec![s::Evidence {
                summary: "Verified results".into(),
                source: Some(s::Source::Task(proof)),
            }],
        }),
    );
    lab.run(
        will,
        0,
        plan(Plan::CompleteObjective {
            objective_id: corpus.clone(),
            note: "Dataset ready".into(),
        }),
    );
    for (person, key, adapter) in [(will, &atlas, "codex"), (&alex, &scout, "claude")] {
        lab.run(
            person,
            0,
            control(ops::Action::ConfigureOperator {
                operator: key.id.clone(),
                settings: ops::Settings {
                    enabled: true,
                    max_run_ms: 1_800_000,
                    ..Default::default()
                },
            }),
        );
        lab.run(
            key,
            0,
            control(ops::Action::RegisterHost {
                model: None,
                on_demand: false,
                host_id: format!("demo-host-{adapter}"),
                label: "Research lab".into(),
                platform: "macos".into(),
                adapter: adapter.into(),
                capacity: 1,
                categories: war_core::ops::Category::all(),
                repos: Default::default(),
            }),
        );
    }
    let work = lab.run(will,0,plan(Plan::AddTask{task:s::TaskDraft{
        objective_id:Some(measure.clone()),title:BENCHMARK.into(),
        body:"Compare the center of each document with both ends. Use the same inputs at every length.".into(),
        role:"Run the benchmark".into(),assignee:Some(engineer.clone()),..Default::default()
    }}));
    let finding = lab.run(
        &scout,
        0,
        plan(Plan::RecordDiscovery(s::DiscoveryDraft {
            objective_id: Some(measure.clone()),
            project_id: Some(project.clone()),
            kind: s::DiscoveryKind::Insight,
            title: "Accuracy falls in the middle of long documents".into(),
            detail:
                "The endpoints stayed stable. The middle third accounted for most missed samples."
                    .into(),
            evidence: vec![s::Evidence {
                summary: "Retrieval measurements".into(),
                source: Some(s::Source::Task(work.clone())),
            }],
            impact: s::Level::High,
            impact_detail: "The mean hides the weakest range".into(),
            confidence: s::Level::Medium,
            uncertainty: "One of three seeds complete".into(),
            next_action: "Publish a position breakdown".into(),
        })),
    );
    let choice = |title: &str, benefit: &str, tradeoff: &str| s::Choice {
        title: title.into(),
        detail: String::new(),
        pros: vec![benefit.into()],
        cons: vec![tradeoff.into()],
        evidence: vec![],
    };
    let decision = lab.run(
        &scout,
        0,
        plan(Plan::ProposeDecision(s::DecisionDraft {
            title: "Which results belong in the paper?".into(),
            context: "The mean hides a gap in the middle third.".into(),
            parties: vec![owner.member_id, colleague.member_id],
            objective_ids: vec![measure.clone()],
            sealed: true,
            options: vec![
                choice("By position", "Shows weak spots", "One more figure"),
                choice("Mean only", "Easy to compare", "Hides the weakest region"),
            ],
            recommend: Some((1, "Readers can see the failure mode".into())),
            ..Default::default()
        })),
    );
    lab.run(
        &alex,
        0,
        plan(Plan::Vote {
            decision_id: decision.clone(),
            option: Some(1),
            reason: "Keep the regional breakdown".into(),
        }),
    );
    lab.run(
        will,
        0,
        plan(Plan::OpenInvestigation(s::InvestigationDraft {
            title: "Check the middle third".into(),
            question: "Does sampling account for the accuracy gap?".into(),
            participants: vec![engineer, analyst],
            concealed: true,
            objective_id: Some(measure.clone()),
            ..Default::default()
        })),
    );
    let pr = intel::PrRef::new("example/retrieval", 42).unwrap();
    lab.run(
        &atlas,
        0,
        Command::Intel(Box::new(intel::Action::Report(intel::Report {
            task_id: work.clone(),
            repo: pr.repo.clone(),
            number: pr.number,
            title: "Split accuracy by position".into(),
            head_sha: "e4d517fa".repeat(5),
            state: intel::PrState::Ready,
            mergeable: intel::Mergeable::Clean,
            checks: Some(intel::Checks {
                passed: 17,
                pending: 1,
                ..Default::default()
            }),
            reviews: Some(vec![intel::PrReview {
                reviewer: "scout".into(),
                sha: "2f7adc00".repeat(5),
                verdict: Verdict::Approved,
            }]),
            depends_on: None,
            verified_at: None,
            source: "Demo report".into(),
        }))),
    );
    let series = lab.run(
        will,
        0,
        Command::CreateTask {
            title: "Research notes".into(),
            body: String::new(),
            project_id: Some(project),
            assignee: None,
            priority: Priority::Normal,
        },
    );
    lab.run(&scout,0,Command::Intel(Box::new(intel::Action::Publish(intel::Publish {
        task_id:series,claim_id:None,title:"Retrieval study · weekly report".into(),
        summary:"Inputs frozen. One decision remains on how to present the results.".into(),
        body:"# Retrieval study\n\nThe dataset is frozen. Accuracy falls in the middle third of long documents.\n\n## Next check\n\nRepeat the run with two more seeds.".into(),
        refs:vec![intel::Reference::Objective(measure),intel::Reference::Discovery(finding),
            intel::Reference::Decision(decision),intel::Reference::Task(work),intel::Reference::PullRequest(pr)],since:None,until:None
    }))));
    // One parallel route on the starting tree is made of ordinary tasks.
    // The report needs both a reproducible example and the research results.
    let step = |title: &str, body: &str, on: s::Node| {
        plan(Plan::AddTask {
            task: s::TaskDraft {
                objective_id: Some(root.clone()),
                title: title.into(),
                body: body.into(),
                depends_on: vec![s::Dependency {
                    on,
                    optional: false,
                }],
                ..Default::default()
            },
        })
    };
    let example = lab.run(will, 0, step(
        "Build a sample notebook",
        "Show how to reproduce one result from the frozen dataset. Include the dataset version and the expected output.",
        s::Node::Objective(corpus),
    ));
    let verify = lab.run(will, 0, step(
        "Run on a clean machine",
        "Use only the notebook instructions. Record any missing setup steps and compare the output with the reference result.",
        s::Node::Task(example),
    ));
    lab.run(
        will,
        0,
        plan(Plan::AddDependency {
            of: s::Node::Objective(result),
            on: s::Node::Task(verify),
            optional: false,
        }),
    );
    let presence = lab.presence();
    Server::over(lab, will, presence)
}
