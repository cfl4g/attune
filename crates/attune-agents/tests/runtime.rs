//! The local model runtime against a scripted llama-server: the app's
//! `ModelServer` starts `fake-llama-server` exactly as it starts the real
//! one, on a free loopback port, and talks to it over HTTP. No model, no
//! network.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test helpers")]

mod support;

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use attune_agents::{
    BuiltInModel, Cancel, ChatRequest, DecisionModel, DecisionRequest, LOG_LIMIT, ModelError,
    ModelServer, Priority, RESTART_BACKOFF, ServedModel, Status,
};
use attune_core::clock::{Clock, SystemClock};
use serde_json::json;
use support::{Fixture, listening};

const E4B: BuiltInModel = BuiltInModel::Gemma4E4B;
const BIG: BuiltInModel = BuiltInModel::Gemma4_26B;
const H2O: DecisionModel = DecisionModel::H2OLightning4B;

fn ask(server: &ModelServer, priority: Priority, input: &str) -> Result<String, ModelError> {
    server
        .complete(
            E4B,
            priority,
            &ChatRequest::new("", input),
            &Cancel::new(),
            &mut |_| {},
        )
        .map(|reply| reply.text)
}

fn running_port(server: &ModelServer) -> u16 {
    match server.status() {
        Status::Running { port, .. } => port,
        other => panic!("the server is {other:?}, not running"),
    }
}

#[test]
fn first_request_starts_the_server_and_streams_the_reply() {
    let fixture = Fixture::new("stream");
    fixture.script(
        E4B,
        json!({"load_ms": 300, "replies": [{"text": ["Hel", "lo", " there"], "delay_ms": 20}]}),
    );
    let server = ModelServer::new(fixture.settings());
    assert_eq!(server.status(), Status::Stopped);

    let mut partials = Vec::new();
    let request = ChatRequest::new("Be brief.", "Say hello.");
    let reply = server
        .complete(E4B, Priority::Live, &request, &Cancel::new(), &mut |text| {
            partials.push(text.to_owned())
        })
        .unwrap();

    assert_eq!(reply.text, "Hello there");
    assert_eq!(partials, ["Hel", "Hello", "Hello there"]);
    let timings = reply.timings.unwrap();
    assert_eq!((timings.prompt_tokens, timings.cached_tokens), (120, 80));
    assert!(matches!(
        server.status(),
        Status::Running {
            model: ServedModel::Chat(E4B),
            ..
        }
    ));
    // What reached the server: the request, streamed.
    let sent = &fixture.requests(E4B)[0];
    assert_eq!(
        sent["messages"],
        json!([{"role": "system", "content": "Be brief."}, {"role": "user", "content": "Say hello."}])
    );
    assert_eq!(sent["stream"], true);
    assert_eq!(sent["temperature"], 0);
    assert_eq!(sent["chat_template_kwargs"]["enable_thinking"], false);
    // Started with the server's flags, without --swa-full now that E4B only
    // runs post-meeting synthesis.
    let starts = fixture.starts(E4B);
    assert_eq!(starts.len(), 1);
    for flag in [
        "--host 127.0.0.1",
        "--ctx-size 32768 --parallel 1",
        "-fa on -ctk q8_0 -ctv q8_0",
        "--jinja --cache-reuse 256",
        "--spec-type draft-mtp",
    ] {
        assert!(
            starts[0].contains(flag),
            "{flag} missing from {}",
            starts[0]
        );
    }
    assert!(
        !starts[0].contains("--swa-full"),
        "post-meeting E4B should not pass --swa-full: {}",
        starts[0]
    );

    // The next request reuses the running server.
    assert_eq!(
        ask(&server, Priority::Background, "again").unwrap(),
        "Hello there"
    );
    assert_eq!(fixture.starts(E4B).len(), 1);
}

#[test]
fn a_structured_reply_follows_its_schema_and_carries_logprobs() {
    let fixture = Fixture::new("schema");
    fixture.script(
        E4B,
        json!({"replies": [{"text": ["{\"q1\":", "true", "}"], "logprobs": true}]}),
    );
    let server = ModelServer::new(fixture.settings());
    let schema =
        json!({"type": "object", "properties": {"q1": {"type": "boolean"}}, "required": ["q1"]});
    let mut request =
        ChatRequest::new("Answer each question.", "q1: is it raining?").with_schema(schema.clone());
    request.top_logprobs = Some(20);

    let reply = server
        .complete(E4B, Priority::Live, &request, &Cancel::new(), &mut |_| {})
        .unwrap();

    assert_eq!(reply.json().unwrap(), json!({"q1": true}));
    let tokens: Vec<&str> = reply
        .logprobs
        .iter()
        .map(|token| token.token.as_str())
        .collect();
    assert_eq!(tokens, ["{\"q1\":", "true", "}"]);
    assert_eq!(
        reply.logprobs[1].top,
        [("true".to_owned(), -0.25), ("false".to_owned(), -1.5)]
    );
    let sent = &fixture.requests(E4B)[0];
    assert_eq!(sent["response_format"]["json_schema"]["schema"], schema);
    assert_eq!(sent["top_logprobs"], 20);
}

#[test]
fn cancelling_mid_reply_returns_at_once_and_stops_the_generation() {
    let fixture = Fixture::new("cancel");
    let slow: Vec<String> = (0..50).map(|n| format!("word{n} ")).collect();
    fixture.script(
        E4B,
        json!({"replies": [{"text": slow, "delay_ms": 100}, {"text": ["next"]}]}),
    );
    let server = ModelServer::new(fixture.settings());
    let cancel = Cancel::new();
    let clock = SystemClock;
    let mut cancelled_at = None;

    let result = server.complete(
        E4B,
        Priority::Live,
        &ChatRequest::new("", "talk"),
        &cancel,
        &mut |text| {
            if text.starts_with("word0 word1") && cancelled_at.is_none() {
                cancel.cancel();
                cancelled_at = Some(clock.now());
            }
        },
    );

    assert_eq!(result, Err(ModelError::Cancelled));
    let returned_after = clock.now() - cancelled_at.unwrap();
    assert!(
        returned_after < Duration::from_millis(300),
        "returned {returned_after:?} after the cancel"
    );
    // The connection closed, so the server stopped writing that reply...
    assert!(
        fixture.eventually(Duration::from_secs(3), || fixture.events(E4B)
            == ["disconnected 0"]),
        "{:?}",
        fixture.events(E4B)
    );
    // ...and still answers the next request without a restart.
    assert_eq!(ask(&server, Priority::Live, "again").unwrap(), "next");
    assert_eq!(fixture.starts(E4B).len(), 1);
}

#[test]
fn a_crash_fails_its_request_and_the_next_request_restarts_the_server_after_a_backoff() {
    let fixture = Fixture::new("crash");
    fixture.script(
        E4B,
        json!({"replies": [{"text": ["a", "b", "c"], "crash_after": 1}, {"text": ["fine"]}]}),
    );
    let server = ModelServer::new(fixture.settings());

    let crashed = ask(&server, Priority::Live, "first");
    assert!(
        matches!(crashed, Err(ModelError::ServerExited { .. })),
        "{crashed:?}"
    );
    assert_eq!(server.status(), Status::Stopped);

    let clock = SystemClock;
    let started = clock.now();
    assert_eq!(ask(&server, Priority::Live, "second").unwrap(), "fine");
    assert!(
        clock.now() - started >= RESTART_BACKOFF,
        "restarted without waiting"
    );
    assert_eq!(fixture.starts(E4B).len(), 2);
}

#[test]
fn a_server_that_exits_while_loading_reports_what_it_said() {
    let fixture = Fixture::new("load-exit");
    fixture.script(
        E4B,
        json!({"exit_on_start": true, "replies": [{"text": ["never"]}]}),
    );
    let server = ModelServer::new(fixture.settings());

    match ask(&server, Priority::Live, "hello") {
        Err(ModelError::ServerFailed { reason, log }) => {
            assert!(reason.contains("exited"), "{reason}");
            assert!(
                log.ends_with("error: failed to load model: the fake was told to fail"),
                "{log}"
            );
        }
        other => panic!("expected ServerFailed, got {other:?}"),
    }
    let written =
        std::fs::read_to_string(fixture.dir.join("logs").join("llama-server.log")).unwrap();
    assert!(written.contains("failed to load model"), "{written}");
    assert_eq!(server.status(), Status::Stopped);
}

#[test]
fn a_server_that_never_finishes_loading_is_stopped_at_the_start_timeout() {
    let fixture = Fixture::new("load-slow");
    fixture.script(
        E4B,
        json!({"load_ms": 60_000, "replies": [{"text": ["never"]}]}),
    );
    let mut settings = fixture.settings();
    settings.start_timeout = Duration::from_millis(800);
    let server = ModelServer::new(settings);

    match ask(&server, Priority::Live, "hello") {
        Err(ModelError::ServerFailed { reason, .. }) => {
            assert!(reason.contains("did not finish loading"), "{reason}")
        }
        other => panic!("expected ServerFailed, got {other:?}"),
    }
    assert_eq!(server.status(), Status::Stopped);
}

#[test]
fn an_idle_server_stops_after_the_idle_timeout() {
    let fixture = Fixture::new("idle");
    fixture.script(E4B, json!({"replies": [{"text": ["hi"]}]}));
    let mut settings = fixture.settings();
    settings.idle_timeout = Duration::from_millis(600);
    let server = ModelServer::new(settings);

    let clock = SystemClock;
    assert_eq!(ask(&server, Priority::Live, "hello").unwrap(), "hi");
    let done = clock.now();
    let port = running_port(&server);
    assert!(listening(port));

    assert!(
        fixture.eventually(Duration::from_secs(5), || server.status()
            == Status::Stopped)
    );
    let stopped_after = clock.now() - done;
    assert!(
        stopped_after >= Duration::from_millis(600),
        "stopped after {stopped_after:?}"
    );
    assert!(!listening(port), "the stopped server still listens");
    // The next request starts it again.
    assert_eq!(ask(&server, Priority::Live, "again").unwrap(), "hi");
    assert_eq!(fixture.starts(E4B).len(), 2);
}

#[test]
fn live_requests_go_ahead_of_background_requests_that_wait() {
    let fixture = Fixture::new("priority");
    let slow: Vec<&str> = vec!["busy"; 8];
    fixture.script(
        E4B,
        json!({"replies": [{"text": slow, "delay_ms": 100}, {"text": ["ok"]}]}),
    );
    let server = Arc::new(ModelServer::new(fixture.settings()));

    let send = |priority, input: &'static str| {
        let server = Arc::clone(&server);
        thread::spawn(move || ask(&server, priority, input))
    };
    let mut asked = vec![send(Priority::Background, "first")];
    assert!(fixture.eventually(Duration::from_secs(5), || fixture.requests(E4B).len() == 1));
    for (waiting, (priority, input)) in [
        (Priority::Background, "second"),
        (Priority::Background, "third"),
        (Priority::Live, "urgent"),
    ]
    .into_iter()
    .enumerate()
    {
        asked.push(send(priority, input));
        assert!(fixture.eventually(Duration::from_secs(2), || server.waiting() == waiting + 1));
    }
    for request in asked {
        request.join().unwrap().unwrap();
    }

    let order: Vec<String> = fixture
        .requests(E4B)
        .iter()
        .map(|request| {
            request["messages"][0]["content"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(order, ["first", "urgent", "second", "third"]);
}

#[test]
fn a_request_for_the_other_model_replaces_the_server() {
    let fixture = Fixture::new("switch");
    fixture
        .script(E4B, json!({"replies": [{"text": ["small"]}]}))
        .script(BIG, json!({"replies": [{"text": ["big"]}]}));
    let server = ModelServer::new(fixture.settings());

    assert_eq!(ask(&server, Priority::Live, "hello").unwrap(), "small");
    let small_port = running_port(&server);
    let reply = server
        .complete(
            BIG,
            Priority::Live,
            &ChatRequest::new("", "hello"),
            &Cancel::new(),
            &mut |_| {},
        )
        .unwrap();

    assert_eq!(reply.text, "big");
    assert!(matches!(
        server.status(),
        Status::Running {
            model: ServedModel::Chat(BIG),
            ..
        }
    ));
    assert!(!listening(small_port), "the E4B server still runs");
    // The 26B starts without the full sliding-window cache.
    assert!(!fixture.starts(BIG)[0].contains("--swa-full"));
}

#[test]
fn a_request_never_downloads_and_a_prewarm_does() {
    let fixture = Fixture::new("download");
    fixture.downloadable(E4B, json!({"replies": [{"text": ["loaded"]}]}));
    let server = ModelServer::new(fixture.settings());

    assert_eq!(
        ask(&server, Priority::Live, "hello"),
        Err(ModelError::NotInstalled(ServedModel::Chat(E4B)))
    );
    assert_eq!(
        fixture
            .store
            .downloads
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(fixture.starts(E4B).is_empty());

    server.prewarm(E4B);
    assert!(fixture.eventually(Duration::from_secs(5), || matches!(
        server.status(),
        Status::Running {
            model: ServedModel::Chat(E4B),
            ..
        }
    )));
    assert_eq!(
        fixture
            .store
            .downloads
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert!(
        fixture.requests(E4B).is_empty(),
        "a prewarm sends no request"
    );
    assert_eq!(ask(&server, Priority::Live, "hello").unwrap(), "loaded");
    assert_eq!(fixture.starts(E4B).len(), 1);
}

#[test]
fn a_prewarm_never_replaces_a_server_a_request_is_using() {
    let fixture = Fixture::new("prewarm-yields");
    fixture
        .script(
            E4B,
            json!({"replies": [{"text": ["a", "b", "c", "d", "e"], "delay_ms": 100}]}),
        )
        .script(BIG, json!({"replies": [{"text": ["big"]}]}));
    let server = Arc::new(ModelServer::new(fixture.settings()));
    let busy = {
        let server = Arc::clone(&server);
        thread::spawn(move || ask(&server, Priority::Background, "long"))
    };
    assert!(fixture.eventually(Duration::from_secs(5), || fixture.requests(E4B).len() == 1));

    server.prewarm(BIG);
    assert_eq!(busy.join().unwrap().unwrap(), "abcde");
    thread::sleep(Duration::from_millis(300));

    assert!(matches!(
        server.status(),
        Status::Running {
            model: ServedModel::Chat(E4B),
            ..
        }
    ));
    assert!(fixture.starts(BIG).is_empty());
}

#[test]
fn shutdown_stops_the_server_and_refuses_waiting_and_later_requests() {
    let fixture = Fixture::new("shutdown");
    let slow: Vec<&str> = vec!["busy"; 50];
    fixture.script(E4B, json!({"replies": [{"text": slow, "delay_ms": 100}]}));
    let server = Arc::new(ModelServer::new(fixture.settings()));
    let send = |input: &'static str| {
        let server = Arc::clone(&server);
        thread::spawn(move || ask(&server, Priority::Live, input))
    };
    let running = send("running");
    assert!(fixture.eventually(Duration::from_secs(5), || fixture.requests(E4B).len() == 1));
    let port = running_port(&server);
    let waiting = send("waiting");
    assert!(fixture.eventually(Duration::from_secs(2), || server.waiting() == 1));

    server.shutdown();

    assert_eq!(waiting.join().unwrap(), Err(ModelError::Closed));
    assert!(
        running.join().unwrap().is_err(),
        "the reply was cut off by the shutdown"
    );
    assert!(!listening(port));
    assert_eq!(
        ask(&server, Priority::Live, "later"),
        Err(ModelError::Closed)
    );
}

#[test]
fn an_oversized_reply_is_refused() {
    let fixture = Fixture::new("oversized");
    let filler = attune_agents::MAX_REPLY_BYTES + (1 << 20);
    fixture.script(
        E4B,
        json!({"replies": [{"text": ["{"], "filler_bytes": filler}, {"text": ["small"]}]}),
    );
    let server = ModelServer::new(fixture.settings());

    assert_eq!(
        ask(&server, Priority::Live, "everything"),
        Err(ModelError::TooLarge {
            limit: attune_agents::MAX_REPLY_BYTES
        })
    );
    assert_eq!(ask(&server, Priority::Live, "a little").unwrap(), "small");
}

#[test]
fn a_noisy_server_starts_and_its_log_stays_bounded() {
    let fixture = Fixture::new("noisy");
    let noise = LOG_LIMIT + (4 << 20);
    fixture.script(
        E4B,
        json!({"noise_bytes": noise, "replies": [{"text": ["quiet"]}]}),
    );
    let server = ModelServer::new(fixture.settings());

    assert_eq!(ask(&server, Priority::Live, "hello").unwrap(), "quiet");
    let size = std::fs::metadata(fixture.dir.join("logs").join("llama-server.log"))
        .unwrap()
        .len();
    assert!(size <= LOG_LIMIT + 200, "the log is {size} bytes");
}

#[test]
fn server_errors_and_cut_off_replies_are_typed() {
    let fixture = Fixture::new("errors");
    fixture.script(
        E4B,
        json!({"replies": [
            {"status": 500, "message": "the slot is busy"},
            {"text": ["half a rep"], "finish": "length"},
            {"text": [" "], "finish": "stop"},
        ]}),
    );
    let server = ModelServer::new(fixture.settings());

    assert_eq!(
        ask(&server, Priority::Live, "one"),
        Err(ModelError::Http {
            status: 500,
            message: "the slot is busy".into()
        })
    );
    assert_eq!(ask(&server, Priority::Live, "two"), Err(ModelError::CutOff));
    assert_eq!(
        ask(&server, Priority::Live, "three"),
        Err(ModelError::Empty)
    );
}

#[test]
fn the_client_lists_models_and_checks_that_the_schema_is_enforced() {
    let fixture = Fixture::new("probe");
    fixture.script(
        E4B,
        json!({"replies": [
            {"text": ["{\"attune_check\":", "\"7f3c\"}"]},
            {"text": ["The sky is blue."]},
        ]}),
    );
    let server = ModelServer::new(fixture.settings());
    let cancel = Cancel::new();

    let models = server
        .perform(E4B, Priority::Live, &cancel, |client| {
            client.models(&cancel)
        })
        .unwrap();
    assert_eq!(models, ["gemma4-E4B.json"]);
    server
        .perform(E4B, Priority::Live, &cancel, |client| {
            client.check_schema_support(&cancel)
        })
        .unwrap();
    assert!(
        server.perform(E4B, Priority::Live, &cancel, |client| client
            .check_schema_support(&cancel))
            == Err(ModelError::SchemaIgnored("The sky is blue.".into()))
    );
}

#[test]
fn decision_model_starts_with_decision_flags_and_swaps_with_chat_model() {
    let fixture = Fixture::new("decision-swap");
    fixture
        .script(
            H2O,
            json!({"replies": [
                {"answers": {"q": {"YES": 0.9, "NO": 0.1}}, "input_tokens": 312},
            ]}),
        )
        .script(E4B, json!({"replies": [{"text": ["summary"]}]}));
    let server = ModelServer::new(fixture.settings());

    let mut questions = serde_json::Map::new();
    questions.insert("q".into(), json!({"type": "noul", "prompt": "Test?"}));
    let request = DecisionRequest::new("Passage: hello", questions);
    let reply = server
        .decide(H2O, Priority::Live, &request, &Cancel::new())
        .unwrap();
    assert_eq!(
        reply.answers.get("q"),
        Some(&json!({"YES": 0.9, "NO": 0.1}))
    );
    assert_eq!(reply.input_tokens, 312);
    assert!(matches!(
        server.status(),
        Status::Running {
            model: ServedModel::Decision(H2O),
            ..
        }
    ));
    let h2o_port = running_port(&server);

    // Started with the decision model's flags and no draft head.
    let starts = fixture.starts(H2O);
    assert_eq!(starts.len(), 1);
    for flag in [
        "--host 127.0.0.1",
        "-c 8192 -b 2048 -ub 2048 -np 2 --kv-unified -fa on -ctk q8_0 -ctv q8_0",
        "--cache-ram 256",
        "--ctx-checkpoints 8",
        "--checkpoint-min-step 256",
    ] {
        assert!(
            starts[0].contains(flag),
            "{flag} missing from {}",
            starts[0]
        );
    }
    assert!(
        !starts[0].contains("--model-draft"),
        "decision model must not pass --model-draft: {}",
        starts[0]
    );
    assert!(
        !starts[0].contains("--swa-full"),
        "decision model must not pass --swa-full: {}",
        starts[0]
    );

    // Switching to the post-meeting chat model stops the decision server first.
    assert_eq!(
        ask(&server, Priority::Background, "summarize").unwrap(),
        "summary"
    );
    assert!(matches!(
        server.status(),
        Status::Running {
            model: ServedModel::Chat(E4B),
            ..
        }
    ));
    assert!(!listening(h2o_port), "the H2O server still runs after swap");
}

#[test]
fn server_requires_per_launch_bearer_token_passed_via_env() {
    let fixture = Fixture::new("bearer-auth");
    fixture.script(E4B, json!({"replies": [{"text": ["ok"]}]}));
    let server = ModelServer::new(fixture.settings());

    assert_eq!(ask(&server, Priority::Live, "ping").unwrap(), "ok");
    let port = running_port(&server);

    // The secret must never appear on the command line (visible in `ps`).
    let starts = fixture.starts(E4B);
    assert_eq!(starts.len(), 1);
    assert!(
        !starts[0].contains("--api-key"),
        "API key leaked into argv: {}",
        starts[0]
    );

    // Unauthenticated and wrong-key clients on loopback are rejected with 401.
    let unauth = attune_agents::Client::new(
        attune_agents::Endpoint::loopback(port, E4B.id()),
        attune_core::clock::system(),
    );
    assert!(matches!(
        unauth.models(&Cancel::new()),
        Err(ModelError::Http { status: 401, .. })
    ));
    let wrong = attune_agents::Client::new(
        attune_agents::Endpoint::loopback(port, E4B.id()),
        attune_core::clock::system(),
    )
    .with_api_key("wrong-token");
    assert!(matches!(
        wrong.complete(&ChatRequest::new("", "hi"), &Cancel::new(), &mut |_| {}),
        Err(ModelError::Http { status: 401, .. })
    ));
}

#[test]
fn decision_server_runs_v2_fallback_without_interrupting_live_meeting_then_switches_to_v32_on_next_start()
 {
    use attune_agents::{ModelFiles, ModelStore, ServerSettings};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct SwitchingDecisionStore {
        v2_path: std::path::PathBuf,
        v32_path: std::path::PathBuf,
        e4b_path: std::path::PathBuf,
        e4b_draft: std::path::PathBuf,
        v32_installed: Arc<AtomicBool>,
    }

    impl ModelStore for SwitchingDecisionStore {
        fn installed(&self, model: ServedModel) -> Option<ModelFiles> {
            match model {
                ServedModel::Decision(H2O) => {
                    let weights = if self.v32_installed.load(Ordering::Acquire) {
                        self.v32_path.clone()
                    } else {
                        self.v2_path.clone()
                    };
                    Some(ModelFiles {
                        weights,
                        draft: None,
                    })
                }
                ServedModel::Chat(E4B) => Some(ModelFiles {
                    weights: self.e4b_path.clone(),
                    draft: Some(self.e4b_draft.clone()),
                }),
                ServedModel::Chat(_) => None,
            }
        }

        fn download(&self, model: ServedModel) -> Result<ModelFiles, ModelError> {
            Err(ModelError::NotInstalled(model))
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "attune-agents-v2-to-v32-switch-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let v2_path = dir.join("attune-lightning-4b-v2-Q4_K_M.json");
    let v32_path = dir.join("attune-lightning-4b-v3.2-Q4_K_M.json");
    let e4b_path = dir.join("gemma4-E4B.json");
    let e4b_draft = dir.join("gemma4-E4B.draft");
    std::fs::write(
        &v2_path,
        serde_json::to_vec(&json!({"replies": [
            {"answers": {"q": {"YES": 0.2, "NO": 0.8}}, "input_tokens": 100},
            {"answers": {"q": {"YES": 0.3, "NO": 0.7}}, "input_tokens": 100},
        ]}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &v32_path,
        serde_json::to_vec(&json!({"replies": [
            {"answers": {"q": {"YES": 0.95, "NO": 0.05}}, "input_tokens": 100},
        ]}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        &e4b_path,
        serde_json::to_vec(&json!({"replies": [{"text": ["summary"]}]})).unwrap(),
    )
    .unwrap();
    std::fs::write(&e4b_draft, b"draft").unwrap();

    let v32_installed = Arc::new(AtomicBool::new(false));
    let store = Arc::new(SwitchingDecisionStore {
        v2_path: v2_path.clone(),
        v32_path: v32_path.clone(),
        e4b_path,
        e4b_draft,
        v32_installed: Arc::clone(&v32_installed),
    });
    let mut settings = ServerSettings::new(
        std::path::PathBuf::from(support::FAKE_SERVER),
        store,
        dir.join("logs").join("llama-server.log"),
    );
    settings.start_timeout = Duration::from_secs(10);
    let server = ModelServer::new(settings);

    let mut questions = serde_json::Map::new();
    questions.insert("q".into(), json!({"type": "noul", "prompt": "Test?"}));
    let request = DecisionRequest::new("Passage: hello", questions);

    // 1. Only v2 installed -> starts server on v2 weights.
    let first = server
        .decide(H2O, Priority::Live, &request, &Cancel::new())
        .unwrap();
    assert_eq!(
        first.answers.get("q"),
        Some(&json!({"YES": 0.2, "NO": 0.8}))
    );
    let v2_port = running_port(&server);
    let v2_starts =
        std::fs::read_to_string(dir.join("attune-lightning-4b-v2-Q4_K_M.json.starts")).unwrap();
    assert_eq!(v2_starts.lines().count(), 1);
    assert!(v2_starts.contains("attune-lightning-4b-v2-Q4_K_M.json"));

    // 2. v3.2 finishes downloading while the meeting is live -> does NOT interrupt the running server.
    v32_installed.store(true, Ordering::Release);
    let second = server
        .decide(H2O, Priority::Live, &request, &Cancel::new())
        .unwrap();
    assert_eq!(
        second.answers.get("q"),
        Some(&json!({"YES": 0.3, "NO": 0.7}))
    );
    assert_eq!(running_port(&server), v2_port);
    assert!(
        !dir.join("attune-lightning-4b-v3.2-Q4_K_M.json.starts")
            .exists()
    );

    // 3. After post-meeting synthesis stops the v2 server, the next decision start uses v3.2.
    assert_eq!(
        ask(&server, Priority::Background, "summarize").unwrap(),
        "summary"
    );
    assert!(!listening(v2_port));
    let third = server
        .decide(H2O, Priority::Live, &request, &Cancel::new())
        .unwrap();
    assert_eq!(
        third.answers.get("q"),
        Some(&json!({"YES": 0.95, "NO": 0.05}))
    );
    let v32_starts =
        std::fs::read_to_string(dir.join("attune-lightning-4b-v3.2-Q4_K_M.json.starts")).unwrap();
    assert_eq!(v32_starts.lines().count(), 1);
    assert!(v32_starts.contains("attune-lightning-4b-v3.2-Q4_K_M.json"));

    drop(server);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn dropping_server_while_prewarm_is_loading_stops_the_child_before_drop_returns() {
    let fixture = Fixture::new("drop-while-prewarm-loading");
    fixture.script(
        H2O,
        json!({"load_ms": 60_000, "replies": [{"answers": {"q": {"noul": 0.5}}}]}),
    );
    let server = ModelServer::new(fixture.settings());
    server.prewarm(H2O);

    assert!(
        fixture.eventually(Duration::from_secs(5), || {
            fixture
                .start_ports(H2O)
                .first()
                .is_some_and(|&port| listening(port))
        }),
        "prewarm never started the child"
    );
    let port = fixture.start_ports(H2O)[0];
    assert_eq!(
        server.status(),
        Status::Starting(ServedModel::Decision(H2O))
    );

    drop(server);

    assert!(
        !listening(port),
        "child is still listening on port {port} after ModelServer was dropped"
    );
}

#[test]
fn shutdown_while_request_is_loading_stops_the_child_immediately() {
    let fixture = Fixture::new("shutdown-while-loading");
    fixture.script(
        E4B,
        json!({"load_ms": 60_000, "replies": [{"text": ["never"]}]}),
    );
    let server = Arc::new(ModelServer::new(fixture.settings()));
    let caller = {
        let server = Arc::clone(&server);
        thread::spawn(move || ask(&server, Priority::Live, "hello"))
    };

    assert!(
        fixture.eventually(Duration::from_secs(5), || {
            fixture
                .start_ports(E4B)
                .first()
                .is_some_and(|&port| listening(port))
        }),
        "request never started the child"
    );
    let port = fixture.start_ports(E4B)[0];

    let clock = SystemClock;
    let started = clock.now();
    server.shutdown();
    let elapsed = clock.now() - started;

    assert!(
        !listening(port),
        "child is still listening on port {port} after shutdown()"
    );
    assert_eq!(server.status(), Status::Stopped);
    assert_eq!(caller.join().unwrap(), Err(ModelError::Closed));
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown took {elapsed:?} while loading"
    );
}

#[test]
fn panic_while_server_is_running_stops_the_child() {
    let fixture = Fixture::new("panic-unwind");
    fixture.script(E4B, json!({"replies": [{"text": ["ok"]}]}));
    let port_box = Arc::new(std::sync::Mutex::new(None));
    let port_writer = Arc::clone(&port_box);
    let settings = fixture.settings();

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let server = ModelServer::new(settings);
        assert_eq!(ask(&server, Priority::Live, "ping").unwrap(), "ok");
        *port_writer.lock().unwrap() = Some(running_port(&server));
        panic!("simulated caller panic");
    }));
    assert!(panicked.is_err());

    let port = port_box.lock().unwrap().unwrap();
    assert!(
        !listening(port),
        "child is still listening on port {port} after panic unwind"
    );
}

#[cfg(unix)]
#[test]
fn second_server_on_same_log_does_not_kill_first_live_server_and_clean_stop_removes_record() {
    let fixture = Fixture::new("owner-lock");
    fixture.script(E4B, json!({"replies": [{"text": ["ok"]}]}));
    let first = ModelServer::new(fixture.settings());
    assert_eq!(ask(&first, Priority::Live, "hello").unwrap(), "ok");
    let port = running_port(&first);
    let record_path = fixture.dir.join("logs").join("llama-server.pid.json");
    assert!(
        record_path.exists(),
        "running server should write its verified run record"
    );

    // A second ModelServer pointing at the same log folder sees the held lock
    // and leaves the live first server alone.
    let second = ModelServer::new(fixture.settings());
    assert!(
        listening(port),
        "second ModelServer must not disturb a live owner's child"
    );
    drop(second);

    first.shutdown();
    assert!(!listening(port));
    assert!(
        !record_path.exists(),
        "clean shutdown must remove the run record"
    );
}

#[cfg(unix)]
#[test]
fn unwritable_run_record_logs_protection_failure_and_still_serves() {
    let fixture = Fixture::new("unwritable-record");
    fixture.script(E4B, json!({"replies": [{"text": ["ok"]}]}));
    // Place a directory at `llama-server.pid.json` so `rename` fails with
    // EISDIR even under privileged CI users.
    let logs = fixture.dir.join("logs");
    let record_dir = logs.join("llama-server.pid.json");
    std::fs::create_dir_all(&record_dir).unwrap();

    let server = ModelServer::new(fixture.settings());
    assert_eq!(ask(&server, Priority::Live, "hello").unwrap(), "ok");
    server.shutdown();

    let written = std::fs::read_to_string(logs.join("llama-server.log")).unwrap();
    assert!(
        written.contains("[Attune] orphan protection failed at rename run record:"),
        "expected protection error in llama-server.log, got:\n{written}"
    );
}
