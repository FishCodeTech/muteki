//! Standalone property-test verifier for core Muteki server invariants.
//! Invoked via: `cargo run --profile local -p muteki-server --features verify-props --bin muteki-verify-props`

use std::{env, process::ExitCode};

use muteki_server::{
    ControlReceiptCache,
    activity,
    agent_runtime::{RuntimeError, credentials as runtime_credentials},
    attachment_delivery,
    browser_headless::browser_policy,
    chat_core,
    composer,
    conversation_view,
    control::{self, OrchestrationProfile, OrchestrationSource, Settings, SubagentPolicy},
    control_api, control_observe,
    engine::{EngineConfig, HeadlessEngine},
    local_origin_accepted,
    native_chat,
    runs::{self, container_exec},
    runs::src_api,
    runs::src_api::debug_logs::{DebugExportError, build_debug_archive},
    store::{self, Store},
    workbench_settings,
    workspace_read_api,
};
use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use muteki_channel::{
    CAP_HDR_DICT, CAP_ZSTD, ChannelEndpoint, ChannelRequest, ConnectOptions,
    FLAG_BINARY, FLAG_COMPRESSED_ZSTD, FLAG_FIN, OpKind, connect_endpoint, load_or_generate_cert,
    wire::{
        EncodeOptions, Frame, FrameBody, GoAwayPayload, HelloPayload, OpenReqPayload,
        OpenResPayload, ResetPayload, decode_frame, decode_preface, encode_frame_with_stats,
        encode_preface,
    },
};
use std::io::Read as _;
use proptest::{
    prelude::*,
    test_runner::{Config, TestRunner},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn cases_per_suite() -> u32 {
    env::var("MUTEKI_PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(128)
}

fn runner(name: &'static str) -> TestRunner {
    let mut cfg = Config::default();
    cfg.cases = cases_per_suite();
    cfg.failure_persistence = None;
    let _ = name;
    TestRunner::new(cfg)
}

fn run_prop<S: Strategy>(
    name: &'static str,
    strategy: S,
    test: impl Fn(S::Value) -> Result<(), TestCaseError>,
) -> Result<(), String> {
    let mut r = runner(name);
    r.run(&strategy, test)
        .map(|()| println!("PASS  [rust-prop] {name} ({} cases)", cases_per_suite()))
        .map_err(|err| format!("FAIL  [rust-prop] {name}: {err}"))
}

fn run_once(
    name: &'static str,
    test: impl FnOnce() -> Result<(), TestCaseError>,
) -> Result<(), String> {
    match test() {
        Ok(()) => {
            println!("PASS  [rust-prop] {name} (1 case)");
            Ok(())
        }
        Err(err) => Err(format!("FAIL  [rust-prop] {name}: {err}")),
    }
}

fn reset_case_dir(path: &std::path::Path) -> Result<std::path::PathBuf, TestCaseError> {
    if path.exists() {
        std::fs::remove_dir_all(path).map_err(|e| TestCaseError::fail(e.to_string()))?;
    }
    std::fs::create_dir_all(path).map_err(|e| TestCaseError::fail(e.to_string()))?;
    Ok(path.to_path_buf())
}

fn safe_text_strategy() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            Just('\n'),
            Just('\r'),
            Just('\t'),
            proptest::char::range(' ', '~'),
            proptest::char::range('\u{4e00}', '\u{9fff}'),
        ],
        0..120,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

fn filename_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        safe_text_strategy(),
        Just("".to_owned()),
        Just("..".to_owned()),
        Just("../etc/passwd".to_owned()),
        Just("a/b\\c:d\0.txt".to_owned()),
        Just("BEGIN ATTACHED FILE CONTENTS.md".to_owned()),
    ]
}

fn json_leaf_strategy() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(|n| json!(n)),
        safe_text_strategy().prop_map(Value::String),
    ]
}

fn json_value_strategy() -> impl Strategy<Value = Value> {
    json_leaf_strategy().prop_recursive(3, 24, 6, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..5).prop_map(Value::Array),
            proptest::collection::btree_map("[a-z_]{1,12}", inner, 0..6)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

fn main() -> ExitCode {
    if env::args_os().len() > 1 {
        eprintln!("muteki-verify-props does not accept subcommands");
        return ExitCode::FAILURE;
    }
    let prop_root = tempfile::tempdir().expect("tempdir for verify_props root");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio multi_thread runtime");
    let mut errors = Vec::new();

    let res = run_prop(
        "attachment_content_and_delivery_separation",
        (
            safe_text_strategy(),
            proptest::collection::vec((filename_strategy(), safe_text_strategy()), 0..4),
        ),
        |(user_text, files_spec)| {
            let files: Vec<(Value, Vec<u8>)> = files_spec
                .iter()
                .enumerate()
                .map(|(idx, (name, body))| {
                    let bytes = body.as_bytes().to_vec();
                    (
                        json!({
                            "artifact_id": format!("att-{idx}"),
                            "name": name,
                            "media_type": "text/plain",
                        }),
                        bytes,
                    )
                })
                .collect();

            let (content, delivery) = chat_core::attachment_content_and_delivery(&user_text, files)
                .map_err(|e| TestCaseError::fail(format!("unexpected error: {e}")))?;

            if files_spec.is_empty() {
                prop_assert_eq!(content, json!(user_text));
                prop_assert!(delivery.is_empty());
                return Ok(());
            }

            let parts = content.as_array().ok_or_else(|| TestCaseError::fail("expected parts array"))?;
            prop_assert_eq!(delivery.len(), files_spec.len());

            if user_text.is_empty() {
                prop_assert_eq!(parts.len(), files_spec.len());
            } else {
                prop_assert_eq!(parts.len(), files_spec.len() + 1);
                prop_assert_eq!(&parts[0], &json!({"type": "text", "text": user_text}));
            }

            let att_offset = usize::from(!user_text.is_empty());
            for (idx, (_, body)) in files_spec.iter().enumerate() {
                let block_text = parts[att_offset + idx]["text"]
                    .as_str()
                    .ok_or_else(|| TestCaseError::fail("attachment block must be text"))?;
                prop_assert!(block_text.starts_with("BEGIN ATTACHED FILE CONTENTS"));
                prop_assert!(block_text.ends_with("END ATTACHED FILE CONTENTS"));
                prop_assert_eq!(delivery[idx]["channel"].as_str(), Some("text_blocks"));
                prop_assert_eq!(delivery[idx]["size"].as_u64(), Some(body.len() as u64));
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "attachment_content_rejects_control_bytes_and_unsupported_mime",
        (safe_text_strategy(), filename_strategy(), 0u8..31u8),
        |(user_text, name, ctrl)| {
            prop_assume!(!matches!(ctrl, b'\n' | b'\r' | b'\t'));
            let bad_text_file = vec![(
                json!({"artifact_id": "id-1", "name": name, "media_type": "text/plain"}),
                vec![b'a', ctrl, b'b'],
            )];
            prop_assert!(chat_core::attachment_content_and_delivery(&user_text, bad_text_file).is_err());

            let bad_mime_file = vec![(
                json!({"artifact_id": "id-2", "name": name, "media_type": "application/pdf"}),
                b"%PDF-1.4".to_vec(),
            )];
            prop_assert!(chat_core::attachment_content_and_delivery(&user_text, bad_mime_file).is_err());
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "attachment_delivery_prepare_containment_and_handoff_integrity",
        (
            filename_strategy(),
            proptest::collection::vec(any::<u8>(), 0..256),
            safe_text_strategy(),
        ),
        |(name, bytes, message_text)| {
            let dir = reset_case_dir(&prop_root.path().join("attachment_delivery"))?;
            let cwd_canon = dir.canonicalize().map_err(|e| TestCaseError::fail(e.to_string()))?;
            let att_root = cwd_canon.join(".muteki").join("attachments");
            let id = uuid::Uuid::new_v4().to_string();
            let digest = format!("{:x}", Sha256::digest(&bytes));
            let meta = json!({
                "artifact_id": id,
                "name": name,
                "media_type": "application/octet-stream",
                "size": bytes.len(),
                "sha256": digest,
            });

            let (attachments, delivery) = attachment_delivery::prepare(&dir, vec![(meta.clone(), bytes.clone())], false)
                .map_err(|e| TestCaseError::fail(format!("prepare failed: {e}")))?;

            prop_assert_eq!(attachments.len(), 1);
            prop_assert_eq!(delivery.len(), 1);
            let staged_path = attachments[0]
                .source_path
                .as_deref()
                .ok_or_else(|| TestCaseError::fail("missing source_path"))?;
            let staged_canon = std::path::Path::new(staged_path)
                .canonicalize()
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert!(staged_canon.starts_with(&att_root));
            let disk_bytes = std::fs::read(&staged_canon).map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(disk_bytes, bytes.clone());

            let mut bad_digest = meta.clone();
            bad_digest["sha256"] = json!("0".repeat(64));
            if digest != "0".repeat(64) {
                prop_assert!(attachment_delivery::prepare(&dir, vec![(bad_digest, bytes.clone())], false).is_err());
            }
            let mut bad_size = meta;
            bad_size["size"] = json!(bytes.len() + 1);
            prop_assert!(attachment_delivery::prepare(&dir, vec![(bad_size, bytes)], false).is_err());

            let msg = json!({
                "message_id": "m1",
                "text": message_text,
                "source_thread_id": "t0",
                "attachments": [id],
            });
            let refs = attachment_delivery::handoff_refs([&msg], |_| true);
            prop_assert_eq!(refs.len(), 1);
            prop_assert_eq!(&refs[0]["attachments"], &json!([id]));
            prop_assert_eq!(&msg["text"], &json!(message_text));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "local_origin_and_browser_policy_boundaries",
        (
            1025u16..60000u16,
            prop_oneof![Just("127.0.0.1"), Just("localhost"), Just("[::1]")],
            "[a-z0-9]{1,10}\\.example",
            any::<bool>(),
        ),
        |(port, loopback_host, ext_host, exposed)| {
            let host_header = format!("{ext_host}:{port}");
            prop_assert!(local_origin_accepted(None, Some(&host_header), exposed));

            let lb_origin = format!("http://{loopback_host}:{port}");
            prop_assert!(local_origin_accepted(Some(&lb_origin), Some(&host_header), exposed));

            let ext_origin = format!("http://{ext_host}:{port}");
            let spoof_origin = format!("http://127.0.0.1.{ext_host}:{port}");
            prop_assert_eq!(
                local_origin_accepted(Some(&ext_origin), Some(&host_header), exposed),
                exposed
            );
            prop_assert!(!local_origin_accepted(
                Some(&spoof_origin),
                Some(&host_header),
                exposed
            ));
            prop_assert!(!local_origin_accepted(
                Some("javascript:alert(1)"),
                Some(&host_header),
                exposed
            ));

            let ui_port = if port == 3101 || port == 3103 { port + 1 } else { port };
            let ui_origin = format!("http://{loopback_host}:{ui_port}");
            let api_port = ui_port.saturating_add(1).max(1025);
            let ports = browser_policy::protected_ports(api_port, Some(&ui_origin));
            prop_assert!(ports.windows(2).all(|w| w[0] < w[1]));
            prop_assert!(ports.contains(&api_port));
            prop_assert!(ports.contains(&3101));
            prop_assert!(ports.contains(&3103));
            prop_assert!(ports.contains(&ui_port));

            let origins = browser_policy::browser_origins(api_port, Some(&ui_origin));
            prop_assert!(origins.windows(2).all(|w| w[0] < w[1]));
            if api_port != 3101 {
                prop_assert!(origins.contains(&"http://127.0.0.1:3101".to_owned()));
                prop_assert!(origins.contains(&"http://localhost:3101".to_owned()));
            }
            let valid_target = reqwest::Url::parse(&format!("{ui_origin}/chat/abc?x=1")).unwrap();
            prop_assert!(browser_policy::allowed(&valid_target, &origins));

            let with_creds = reqwest::Url::parse(&format!("http://user:pass@{loopback_host}:{ui_port}/")).unwrap();
            prop_assert!(!browser_policy::allowed(&with_creds, &origins));

            let bad_scheme = reqwest::Url::parse("file:///etc/passwd").unwrap();
            prop_assert!(!browser_policy::allowed(&bad_scheme, &origins));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "store_roundtrip_cas_legacy_fold_and_redaction",
        (
            "[a-z]{1,12}",
            json_value_strategy(),
            json_value_strategy(),
            safe_text_strategy(),
            safe_text_strategy(),
        ),
        |(id, val1, val2, user_msg, assistant_msg)| {
            let store = Store::open(":memory:").map_err(|e| TestCaseError::fail(e.to_string()))?;
            store.put("prop_col", &id, &val1).map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(store.get("prop_col", &id).unwrap(), Some(val1.clone()));

            let first = store.put_if_absent("prop_once", &id, &val1).unwrap();
            let second = store.put_if_absent("prop_once", &id, &val2).unwrap();
            prop_assert!(first);
            prop_assert!(!second);
            prop_assert_eq!(store.get("prop_once", &id).unwrap(), Some(val1.clone()));

            prop_assert!(store.compare_and_put("prop_cas", &id, 1, val1.clone()).unwrap().is_err());
            let ok = store.compare_and_put("prop_cas", &id, 0, val1.clone()).unwrap();
            prop_assert!(ok.is_ok());
            prop_assert_eq!(ok.unwrap()["version"].as_u64(), Some(1));
            prop_assert!(store.compare_and_put("prop_cas", &id, 0, val2.clone()).unwrap().is_err());
            let stored = store.get("prop_cas", &id).unwrap().unwrap();
            prop_assert_eq!(&stored["values"], &val1);

            let legacy = vec![
                json!({"message_id": "m1", "role": "user", "text": user_msg}),
                json!({"message_id": "m2", "role": "assistant", "text": assistant_msg}),
                json!({"message_id": "m3", "role": "unknown_legacy_role"}),
            ];
            let folded = chat_core::fold_messages(&legacy);
            prop_assert_eq!(folded.len(), 2);
            prop_assert_eq!(&folded[0]["text"], &json!(user_msg));
            prop_assert_eq!(&folded[1]["text"], &json!(assistant_msg));

            let secret_key = "api_key";
            let mut payload = json!({
                "public_field": val1,
                secret_key: val2,
                "nested": {
                    "token": "top-secret-token",
                    "safe_label": "keep-me",
                    "items": [{"password": "1234", "name": "ok"}],
                }
            });
            workbench_settings::redact_request(&mut payload);
            prop_assert_eq!(&payload[secret_key], &json!("[REDACTED]"));
            prop_assert_eq!(&payload["nested"]["token"], &json!("[REDACTED]"));
            prop_assert_eq!(&payload["nested"]["items"][0]["password"], &json!("[REDACTED]"));
            prop_assert_eq!(&payload["public_field"], &val1);
            prop_assert_eq!(&payload["nested"]["safe_label"], &json!("keep-me"));
            prop_assert_eq!(&payload["nested"]["items"][0]["name"], &json!("ok"));

            let once = payload.clone();
            workbench_settings::redact_request(&mut payload);
            prop_assert_eq!(payload, once);
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "byte_size_limits_and_typed_error_contract",
        (
            1u64..1024u64,
            prop_oneof![Just(""), Just("b"), Just("k"), Just("kb"), Just("m"), Just("mb"), Just("g"), Just("gb")],
            any::<bool>(),
            safe_text_strategy(),
        ),
        |(amount, unit, retryable, message)| {
            let input = json!(format!(" {amount}{} ", unit.to_ascii_uppercase()));
            let (normalized, bytes) = container_exec::parse_byte_size(&input, "worker_output_limit")
                .map_err(|e| TestCaseError::fail(format!("valid size rejected: {e}")))?;
            let expected_scale = match unit {
                "" | "b" => 1u64,
                "k" | "kb" => 1024u64,
                "m" | "mb" => 1024u64 * 1024,
                "g" | "gb" => 1024u64 * 1024 * 1024,
                _ => unreachable!(),
            };
            prop_assert_eq!(bytes, amount * expected_scale);
            prop_assert!(!normalized.contains(' '));

            for invalid in [json!(true), json!(false), json!(""), json!("0m"), json!("-10g"), json!("12z")] {
                prop_assert!(container_exec::parse_byte_size(&invalid, "worker_output_limit").is_err());
            }

            let err = if retryable {
                RuntimeError::retryable("runtime.output_limit_exceeded", message.clone())
            } else {
                RuntimeError::new("capability.unsupported", message.clone())
            };
            let (status, axum::Json(body)) = native_chat::failure(&err);
            prop_assert!(status.is_client_error());
            prop_assert_eq!(body["error"]["code"].as_str(), Some(err.code));
            prop_assert_eq!(body["error"]["message"].as_str(), Some(message.as_str()));
            prop_assert_eq!(body["error"]["retryable"].as_bool(), Some(retryable));
            prop_assert!(!body["error"]["category"].as_str().unwrap_or("").is_empty());
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    // 5. Two-layer orchestration mode isolation, inheritance & digest invariants
    let res = run_prop(
        "orchestration_mode_isolation_and_inheritance",
        (
            prop_oneof![Just("codex"), Just("claude"), Just("gemini"), Just("pi")],
            prop_oneof![Just("gpt-5"), Just("claude-sonnet"), Just("gemini-2.5-pro")],
            prop_oneof![Just(""), Just("low"), Just("medium"), Just("high")],
            prop_oneof![Just(""), Just("planner"), Just("reviewer"), Just("researcher")],
            prop_oneof![Just(""), Just("planner"), Just("reviewer"), Just("implementer")],
            prop_oneof![Just(""), Just("verifier"), Just("reviewer")],
            any::<bool>(),
        ),
        |(src_provider, src_model, src_effort, chat_default, src_default, legacy_default, has_override)| {
            prop_assert_eq!(control::normalize_orchestration_mode(""), Some("conversation"));
            prop_assert_eq!(control::normalize_orchestration_mode("Chat"), Some("conversation"));
            prop_assert_eq!(control::normalize_orchestration_mode("conversation"), Some("conversation"));
            prop_assert_eq!(control::normalize_orchestration_mode(" SRC "), Some("src"));
            prop_assert_eq!(control::normalize_orchestration_mode("ctf"), None);
            prop_assert_eq!(control::normalize_orchestration_mode("pentest"), None);

            let mut base = OrchestrationProfile::default();
            base.default_role = format!("  {chat_default}  ");
            base = base.sanitized();
            let base_once = base.clone().sanitized();
            prop_assert_eq!(&base, &base_once);
            prop_assert_eq!(base.digest(), base_once.digest());

            let mut src_profile = OrchestrationProfile::default();
            src_profile.default_role = format!(" {src_default} ");
            if let Some(reviewer) = src_profile.roles.iter_mut().find(|r| r.id == "reviewer") {
                reviewer.mode = "pinned".to_owned();
                reviewer.provider = src_provider.to_owned();
                reviewer.model = src_model.to_owned();
                reviewer.effort = src_effort.to_owned();
            }
            src_profile = src_profile.sanitized();
            prop_assert_ne!(src_profile.digest(), base.digest());

            let mut cfg = Settings {
                subagent_policy: SubagentPolicy {
                    default_role: legacy_default.to_owned(),
                    ..SubagentPolicy::default()
                },
                orchestration: base.clone(),
                ..Settings::default()
            };
            if has_override {
                cfg.orchestration_overrides
                    .insert(control::ORCHESTRATION_MODE_SRC.to_owned(), src_profile.clone());
            }

            let resolved_chat = cfg.orchestration_for_mode("conversation");
            let resolved_src = cfg.orchestration_for_mode("src");
            prop_assert_eq!(resolved_chat.mode, "conversation");
            prop_assert_eq!(resolved_chat.source, OrchestrationSource::Default);
            prop_assert_eq!(&resolved_chat.profile, &base);
            prop_assert_eq!(resolved_src.mode, "src");

            if has_override {
                prop_assert_eq!(resolved_src.source, OrchestrationSource::ModeOverride);
                prop_assert_eq!(&resolved_src.profile, &src_profile);
                prop_assert_eq!(
                    cfg.effective_default_role(&resolved_src),
                    (!src_default.is_empty()).then(|| src_default.to_owned())
                );
            } else {
                prop_assert_eq!(resolved_src.source, OrchestrationSource::Default);
                prop_assert_eq!(&resolved_src.profile, &base);
                let expected_chat_role = if !chat_default.is_empty() {
                    Some(chat_default.to_owned())
                } else if !legacy_default.is_empty() {
                    Some(legacy_default.to_owned())
                } else {
                    None
                };
                prop_assert_eq!(cfg.effective_default_role(&resolved_src), expected_chat_role);
            }

            // Reverting SRC override immediately restores inheritance from chat base
            cfg.orchestration_overrides.remove(control::ORCHESTRATION_MODE_SRC);
            let reverted = cfg.orchestration_for_mode("src");
            prop_assert_eq!(reverted.source, OrchestrationSource::Default);
            prop_assert_eq!(reverted.profile, base);
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "capability_truthfulness_and_skill_scoping",
        (any::<bool>(), any::<bool>(), any::<bool>()),
        |(restart_bound, campaign, use_pentest)| {
            let prompt = muteki_server::runs::ctf_step_system_prompt(restart_bound);
            prop_assert!(!prompt.contains("/var/lib/muteki-hosted"));
            prop_assert!(!prompt.contains("/proc"));
            if restart_bound {
                prop_assert!(prompt.contains("restart_target"));
            } else {
                prop_assert!(!prompt.contains("restart_target"));
            }

            let mode = if use_pentest { "pentest" } else { "ctf" };
            let skill = muteki_server::runs::worker::render_blackboard_skill(
                mode,
                restart_bound,
                campaign,
            );
            if use_pentest {
                prop_assert!(!skill.contains("submit-flag"));
                prop_assert!(!skill.contains("restart-target"));
                prop_assert!(skill.contains("submit-report"));
                prop_assert!(skill.contains("recent-evidence"));
            } else {
                prop_assert!(skill.contains("submit-flag"));
                prop_assert!(!skill.contains("submit-report"));
                prop_assert_eq!(skill.contains("restart-target"), restart_bound);
                prop_assert_eq!(
                    skill.contains("MUTEKI_WORKER_EXECUTION_MODE=campaign"),
                    campaign
                );
            }

            let mut available = vec!["blackboard".to_owned(), "submit-fact".to_owned()];
            if restart_bound {
                available.push("restart_target".to_owned());
            }
            prop_assert!(
                muteki_server::runs::worker::validate_requested_capabilities(
                    &["blackboard".to_owned()],
                    &available
                )
                .is_ok()
            );
            let req_restart = vec!["restart_target".to_owned()];
            prop_assert_eq!(
                muteki_server::runs::worker::validate_requested_capabilities(
                    &req_restart,
                    &available
                )
                .is_ok(),
                restart_bound
            );
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "step_tracker_syncs_live_claimed_running",
        (1u64..1000u64, any::<bool>(), "[a-z][a-z0-9-]{2,12}"),
        |(claim_seq, concluded, worker_name)| {
            let dir = reset_case_dir(&prop_root.path().join("step_tracker"))?;
            let mut snapshot = json!({
                "open_steps": [{
                    "id": "step_001",
                    "action": "probe target",
                    "running": false,
                    "worker_id": "",
                    "has_live_context": false
                }],
                "done_steps": []
            });
            let mut events = vec![json!({
                "seq": claim_seq,
                "event_type": "blackboard.delta",
                "ts": 100.0,
                "payload": {
                    "kind": "intent_claimed",
                    "intent_id": "step_001",
                    "worker": worker_name
                }
            })];
            if concluded {
                events.push(json!({
                    "seq": claim_seq + 1,
                    "event_type": "blackboard.delta",
                    "ts": 105.0,
                    "payload": {
                        "kind": "intent_concluded",
                        "intent_id": "step_001"
                    }
                }));
            }
            muteki_server::runs::apply_step_tracker_from_events(
                &mut snapshot,
                &dir,
                &events,
            );
            let step = &snapshot["open_steps"][0];
            prop_assert_eq!(step["running"].as_bool(), Some(!concluded));
            prop_assert_eq!(step["worker_id"].as_str(), Some(worker_name.as_str()));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "run_titler_parse_and_overwrite_guard",
        ("[a-z0-9]{3,8}", "[a-zA-Z0-9 _-]{3,20}", 85usize..130usize),
        |(host, custom, over_len)| {
            let url_target = format!("https://{host}.example.test:8080/login");
            let same_target = json!({"name": url_target, "target": url_target});
            let empty_name = json!({"name": "", "target": url_target});
            let auto_same = muteki_server::runs::titler::should_auto_title(None, &same_target);
            let auto_empty = muteki_server::runs::titler::should_auto_title(None, &empty_name);
            let auto_custom = muteki_server::runs::titler::should_auto_title(
                Some(custom.trim()),
                &same_target,
            );
            prop_assert!(auto_same);
            prop_assert!(auto_empty);
            prop_assert!(!auto_custom || custom.trim().is_empty());

            let fenced = format!("<think>reasoning</think>\n```json\n{{\"title\":\"{custom} Title\"}}\n```");
            let parsed = muteki_server::runs::titler::parse_title_response(&fenced)
                .ok_or_else(|| TestCaseError::fail("expected fenced JSON title"))?;
            prop_assert!(!parsed.contains('\n'));
            prop_assert!(parsed.ends_with("Title"));

            let long_raw = "x".repeat(over_len);
            let truncated = muteki_server::runs::titler::parse_title_response(&long_raw)
                .ok_or_else(|| TestCaseError::fail("expected plain title"))?;
            prop_assert!(truncated.chars().count() <= 80);

            let store = muteki_server::store::Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = muteki_server::AppState::new(store);
            state
                .store
                .put(
                    "runs",
                    "run-auto",
                    &json!({"id": "run-auto", "name": url_target, "name_autogen": true}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let updated = muteki_server::runs::titler::apply_generated_title(
                &state,
                "run-auto",
                "Auto Named Task",
            )
            .map_err(|e| TestCaseError::fail(e))?;
            prop_assert!(updated);
            let doc = state
                .store
                .get("runs", "run-auto")
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .ok_or_else(|| TestCaseError::fail("missing run-auto"))?;
            prop_assert_eq!(doc["name"].as_str(), Some("Auto Named Task"));

            state
                .store
                .put(
                    "runs",
                    "run-custom",
                    &json!({"id": "run-custom", "name": "Keep Me", "custom_name": "Keep Me", "name_autogen": false}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let overwritten = muteki_server::runs::titler::apply_generated_title(
                &state,
                "run-custom",
                "Should Not Overwrite",
            )
            .map_err(|e| TestCaseError::fail(e))?;
            prop_assert!(!overwritten);
            let custom_doc = state
                .store
                .get("runs", "run-custom")
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .ok_or_else(|| TestCaseError::fail("missing run-custom"))?;
            prop_assert_eq!(custom_doc["name"].as_str(), Some("Keep Me"));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "worker_plugin_staging_idempotent",
        "[a-z][a-z0-9-]{2,10}",
        |skill_slug| {
            let dir = reset_case_dir(&prop_root.path().join("worker_plugin_staging"))?;
            let pkg_dir = dir.join("pkg");
            let skill_dir = pkg_dir.join("skills").join(&skill_slug);
            std::fs::create_dir_all(&skill_dir).map_err(|e| TestCaseError::fail(e.to_string()))?;
            std::fs::write(
                pkg_dir.join("plugin.json"),
                json!({
                    "name": "test-plugin",
                    "version": "0.1.0",
                    "skills": format!("./skills/{skill_slug}")
                })
                .to_string(),
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
            std::fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {skill_slug}\n---\n# Demo\n"),
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let registry = muteki_server::plugins::Registry::open(&dir.join("chat-plugins"))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let installed = registry
                .install(
                    &json!({"kind": "local-dir", "path": pkg_dir.to_string_lossy()}),
                    Some(&json!(["ctf"])),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let pkg_id = installed["id"]
                .as_str()
                .ok_or_else(|| TestCaseError::fail("missing installed plugin id"))?;
            registry
                .update(pkg_id, Some(true), false, None, "", Some(&json!(["ctf"])))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let worker_ws = dir.join("worker-ws");
            std::fs::create_dir_all(&worker_ws).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let first = registry
                .stage_worker_assets(&worker_ws, "pi", "ctf")
                .map_err(|e| TestCaseError::fail(format!("first stage failed: {e}")))?;
            let second = registry
                .stage_worker_assets(&worker_ws, "pi", "ctf")
                .map_err(|e| TestCaseError::fail(format!("second stage failed: {e}")))?;
            prop_assert_eq!(first.skills.len(), 1);
            prop_assert_eq!(first.skills, second.skills);
            prop_assert_eq!(first.extensions, second.extensions);
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "terminal_settlement_and_multi_flag_solved_invariants",
        (
            any::<bool>(),
            any::<bool>(),
            1u64..=4u64,
            any::<bool>(),
            0usize..=3usize,
            any::<bool>(),
            any::<bool>(),
            0usize..7usize,
        ),
        |(
            is_pentest,
            multi_flag,
            expected_flags,
            platform_confirmation_required,
            flags_count,
            doc_solved,
            requested_solved,
            reason_idx,
        )| {
            let mode = if is_pentest { "pentest" } else { "ctf" };
            let reasons = [
                "operator_stop",
                "solved",
                "finished",
                "no_progress",
                "budget_exhausted",
                "preflight_failed",
                "runtime_failure",
            ];
            let requested_reason = reasons[reason_idx % reasons.len()];
            let flags: Vec<String> = (0..flags_count).map(|i| format!("flag{{p-{i}}}")).collect();
            let doc = json!({
                "mode": mode,
                "multi_flag": multi_flag,
                "expected_flags": expected_flags,
                "platform_confirmation_required": platform_confirmation_required,
                "solved": doc_solved,
                "flags": flags,
            });
            let (out_solved, out_reason) = muteki_server::runs::settle_terminal_outcome(
                &doc,
                requested_solved,
                requested_reason,
            );
            let hard_failure = matches!(requested_reason, "preflight_failed" | "runtime_failure");
            if mode == "ctf"
                && multi_flag
                && expected_flags <= 1
                && !platform_confirmation_required
                && flags_count > 0
                && !hard_failure
            {
                prop_assert!(out_solved);
                if matches!(requested_reason, "operator_stop" | "no_progress" | "budget_exhausted") {
                    prop_assert_eq!(out_reason.as_str(), "solved");
                }
            }
            if (platform_confirmation_required || mode == "pentest" || flags_count == 0)
                && !doc_solved
                && !requested_solved
            {
                prop_assert!(!out_solved);
            }
            if expected_flags > 1 && !doc_solved && !requested_solved {
                prop_assert!(!out_solved);
            }
            if hard_failure && !doc_solved && !requested_solved {
                prop_assert!(!out_solved);
                prop_assert_eq!(out_reason.as_str(), requested_reason);
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "local_pi_usage_attribution_and_exclusive_cache_pricing",
        (
            "[a-z0-9-]{4,16}",
            1u64..100_000u64,
            1u64..50_000u64,
            150_000u64..2_000_000u64,
        ),
        |(run_id, input_tok, output_tok, cache_read_tok)| {
            let tid = format!("ctf-pi-{run_id}");
            let mut row = json!({
                "id": format!("turn-{run_id}"),
                "engine": "pi",
                "model": "provider/model",
                "source": "runtime",
                "workspace_kind": "conversation",
                "thread_id": tid,
                "run_id": tid,
                "input_tokens": input_tok,
                "output_tokens": output_tok,
                "cache_read_tokens": cache_read_tok,
                "cache_write_tokens": 0,
            });
            muteki_server::usage_history::normalize_local_pi_ctf_row(&mut row);
            prop_assert_eq!(row["run_id"].as_str(), Some(run_id.as_str()));
            prop_assert_eq!(row["thread_id"].as_str(), Some(tid.as_str()));
            prop_assert_eq!(row["actor_kind"].as_str(), Some("solve"));
            prop_assert_eq!(row["billing_scope"].as_str(), Some("solve"));
            prop_assert_eq!(row["worker_id"].as_str(), Some("cli-pi#1"));
            prop_assert_eq!(row["workspace_kind"].as_str(), Some("ctf"));

            let store = Store::open(":memory:").map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "pricing_live_cache",
                    "public_model_prices",
                    &json!({
                        "document": {
                            "_meta": { "schema_version": 1, "generated_at": "2026-10-29T00:00:00Z" },
                            "provider/model": {
                                "input_cost_per_token": 0.000002,
                                "output_cost_per_token": 0.000004,
                                "cache_read_input_token_cost": 0.0000005,
                                "cache_creation_input_token_cost": 0.0000025
                            }
                        },
                        "fetched_at": 1_800_000_000.0
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let mut rows = vec![row];
            muteki_server::usage_history::price_rows(&store, &mut rows)
                .map_err(TestCaseError::fail)?;
            let cost = rows[0]["cost"].as_f64();
            prop_assert!(cost.is_some_and(|c| c > 0.0));
            prop_assert_eq!(rows[0]["amount_source"].as_str(), Some("catalog"));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "local_pi_session_file_uses_latest_step_context_not_sum",
        proptest::collection::vec((100u64..50_000u64, 10u64..10_000u64), 2..6),
        |steps| {
            let dir = reset_case_dir(&prop_root.path().join("local_pi_session"))?;
            let path = dir.join("session.jsonl");
            let mut lines = String::new();
            let mut last_total = 0u64;
            for (inp, out) in &steps {
                let total = inp + out;
                last_total = total;
                lines.push_str(
                    &json!({
                        "message": {
                            "role": "assistant",
                            "usage": {
                                "input": inp,
                                "output": out,
                                "totalTokens": total
                            }
                        }
                    })
                    .to_string(),
                );
                lines.push('\n');
            }
            lines.push_str(&json!({"message": {"role": "user", "content": "hi"}}).to_string());
            lines.push('\n');
            std::fs::write(&path, lines).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let read = muteki_server::runs::local_pi::read_latest_pi_session_context_used(&path);
            prop_assert_eq!(read, Some(last_total));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "ctf_pi_threads_excluded_from_chat_inbox_snapshot",
        (
            proptest::collection::vec("[a-z0-9]{4,10}", 1..6),
            proptest::collection::vec("[a-z0-9]{4,10}", 1..4),
            proptest::collection::vec("[a-z0-9]{4,10}", 1..4),
            proptest::collection::vec("[a-z0-9]{4,10}", 0..3),
            any::<bool>(),
        ),
        |(normal_tags, ctf_tagged, ctf_prefixed, side_tags, compact)| {
            let store = Store::open(":memory:").map_err(|e| TestCaseError::fail(e.to_string()))?;
            let mut expected_ids = std::collections::BTreeSet::new();
            let mk_doc = |tid: &str, extra: Value| {
                let mut thread = json!({
                    "thread_id": tid,
                    "title": format!("Thread {tid}"),
                    "mode": "conversation",
                    "project_id": null,
                    "updated_at": "2026-11-22T00:00:00Z",
                    "archived": false,
                    "state": {
                        "status": "idle",
                        "running_turn_id": null,
                        "queue_count": 0,
                        "queue_paused": false,
                        "unread": false
                    }
                });
                if let Some(obj) = extra.as_object() {
                    for (k, v) in obj {
                        thread[k] = v.clone();
                    }
                }
                json!({
                    "thread": thread,
                    "queue": [],
                    "runtime": {"adapter_id": "openai", "instance_id": "text"},
                    "messages": [],
                    "turns": [],
                    "event_seq": 1
                })
            };

            for (i, s) in normal_tags.iter().enumerate() {
                let tid = format!("chat-{i}-{s}");
                let doc = mk_doc(&tid, json!({}));
                prop_assert!(!muteki_server::chat::is_ctf_thread(&doc["thread"]));
                store
                    .put("conversation_threads", &tid, &doc)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                expected_ids.insert(tid);
            }
            for (i, s) in ctf_tagged.iter().enumerate() {
                let tid = format!("custom-ctf-{i}-{s}");
                let doc = mk_doc(&tid, json!({"ctf_run_id": format!("run-tagged-{i}-{s}")}));
                prop_assert!(muteki_server::chat::is_ctf_thread(&doc["thread"]));
                store
                    .put("conversation_threads", &tid, &doc)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }
            for (i, s) in ctf_prefixed.iter().enumerate() {
                let tid = format!("ctf-pi-run-{i}-{s}");
                let doc = mk_doc(&tid, json!({}));
                prop_assert!(muteki_server::chat::is_ctf_thread(&doc["thread"]));
                store
                    .put("conversation_threads", &tid, &doc)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }
            for (i, s) in side_tags.iter().enumerate() {
                let tid = format!("side-{i}-{s}");
                let doc = mk_doc(&tid, json!({"side_chat": {"parent_thread_id": "root"}}));
                prop_assert!(!muteki_server::chat::is_ctf_thread(&doc["thread"]));
                store
                    .put("conversation_threads", &tid, &doc)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }

            let snap = muteki_server::chat::inbox_snapshot_from_store(
                &store, "epoch-1", "", 7, compact,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(snap["count"].as_u64(), Some(expected_ids.len() as u64));

            let thread_ids: std::collections::BTreeSet<String> = snap["threads"]
                .as_array()
                .ok_or_else(|| TestCaseError::fail("threads must be array"))?
                .iter()
                .filter_map(|t| t["thread_id"].as_str().map(str::to_owned))
                .collect();
            let summary_ids: std::collections::BTreeSet<String> = snap["summaries"]
                .as_array()
                .ok_or_else(|| TestCaseError::fail("summaries must be array"))?
                .iter()
                .filter_map(|s| s["thread_id"].as_str().map(str::to_owned))
                .collect();

            prop_assert_eq!(thread_ids, expected_ids.clone());
            prop_assert_eq!(summary_ids, expected_ids);
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_debug_logs_bundle_isolates_task_and_redacts_secrets",
        (
            "[a-zA-Z0-9]{12,24}",
            10u64..100_000u64,
            10u64..100_000u64,
            10usize..240usize,
        ),
        |(secret_suffix, input_tokens, output_tokens, extra_chars)| {
            let dir = reset_case_dir(&prop_root.path().join("src_debug_logs"))?;
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(&dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let secret_bearer = format!("br_{secret_suffix}");
            let secret_sk = format!("sk-{secret_suffix}");
            let secret_ghp = format!("ghp_{secret_suffix}");
            let secret_pass = format!("pw_{secret_suffix}");
            let secret_api_key = format!("ak_{secret_suffix}");
            let secret_evt_tok = format!("et_{secret_suffix}");

            let long_traffic_body = "中".repeat(4096 + extra_chars);
            let long_chat_msg = "聊".repeat(4096 + extra_chars);

            store
                .put(
                    "src_tasks",
                    "task-a",
                    &json!({
                        "task_id": "task-a",
                        "title": format!("Alpha Research Bearer {secret_bearer}"),
                        "project_id": "proj-a",
                        "binding": {"task_id": "task-a", "thread_id": "thr-a-main"}
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "src_tasks",
                    "task-b",
                    &json!({
                        "task_id": "task-b",
                        "title": "TASK_B_TITLE_MARKER",
                        "project_id": "proj-b",
                        "binding": {"task_id": "task-b", "thread_id": "thr-b-main"}
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .put(
                    "src_live_records",
                    "srec:task-a:traffic:t1",
                    &json!({
                        "version": 1,
                        "values": {
                            "task_id": "task-a",
                            "kind": "traffic_exchange",
                            "record_id": "t1",
                            "payload": {
                                "headers": [
                                    ["Authorization", format!("Bearer {secret_bearer}")],
                                    ["X-Custom", "safe-header"]
                                ],
                                "body": long_traffic_body,
                                "api_key": secret_api_key,
                                "usage": {
                                    "input_tokens": input_tokens,
                                    "output_tokens": output_tokens
                                }
                            }
                        }
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "src_live_records",
                    "srec:task-b:asset:b1",
                    &json!({
                        "version": 1,
                        "values": {
                            "task_id": "task-b",
                            "kind": "asset",
                            "record_id": "b1",
                            "payload": {"marker": "TASK_B_ONLY_MARKER"}
                        }
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .put(
                    "src_task_events",
                    "evt-a-1",
                    &json!({
                        "task_id": "task-a",
                        "command_id": "cmd-a-1",
                        "token": secret_evt_tok
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "src_source_watermarks",
                    "[\"task-a\",\"src1\"]",
                    &json!({"task_id": "task-a", "source_id": "src1", "next_seq": 3}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "src_domain_outbox",
                    "outbox-a-1",
                    &json!({
                        "outbox_id": "outbox-a-1",
                        "command_id": "cmd-a-1",
                        "effect_id": "eff-a-1",
                        "aggregate_type": "task",
                        "aggregate_id": "task-a"
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "src_domain_effect_receipts",
                    "eff-a-1",
                    &json!({
                        "effect_id": "eff-a-1",
                        "command_id": "cmd-a-1",
                        "state": "completed"
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .put(
                    "runs",
                    "run-a-1",
                    &json!({
                        "run_id": "run-a-1",
                        "src_task_id": "task-a",
                        "proxy_url": format!("https://alice:{secret_pass}@proxy.example.com:8080")
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "runs",
                    "run-b-1",
                    &json!({
                        "run_id": "run-b-1",
                        "src_task_id": "task-b",
                        "note": "TASK_B_RUN_MARKER"
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let mk_event = |tid: &str, seq: u64, eid: &str, text: &str| {
                json!({
                    "event_type": "turn.delta",
                    "event_id": eid,
                    "stream_seq": seq,
                    "payload": {
                        "turn_id": format!("turn-{tid}"),
                        "text": text,
                        "token": secret_evt_tok
                    }
                })
            };

            store
                .chat_commit(
                    "thr-a-main",
                    &json!({
                        "thread": {
                            "thread_id": "thr-a-main",
                            "title": "Main A",
                            "mode": "src",
                            "state": {
                                "status": "idle",
                                "running_turn_id": null,
                                "subagents": [{"agent_id": "thr-a-child"}]
                            }
                        },
                        "messages": [{"text": long_chat_msg}],
                        "turns": [{"turn_id": "turn-1", "status": "completed"}],
                        "_pending_events": [mk_event("thr-a-main", 1, "e-a-1", &format!("Bearer {secret_bearer}"))]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .chat_commit(
                    "thr-a-child",
                    &json!({
                        "thread": {
                            "thread_id": "thr-a-child",
                            "title": "Child A",
                            "mode": "src",
                            "src_delegation": {
                                "task_id": "task-a",
                                "parent_thread_id": "thr-a-main"
                            },
                            "state": {
                                "status": "completed",
                                "lineage": {"parent_thread_id": "thr-a-main"},
                                "subagents": [{"thread_id": "thr-a-grandchild"}]
                            }
                        },
                        "messages": [],
                        "turns": [],
                        "_pending_events": [mk_event("thr-a-child", 1, "e-a-2", &secret_sk)]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .chat_commit(
                    "thr-a-grandchild",
                    &json!({
                        "thread": {
                            "thread_id": "thr-a-grandchild",
                            "title": "Grandchild A",
                            "mode": "src",
                            "state": {
                                "status": "completed",
                                "lineage": {"parent_thread_id": "thr-a-child"}
                            }
                        },
                        "messages": [],
                        "turns": [],
                        "_pending_events": [mk_event("thr-a-grandchild", 1, "e-a-3", "grandchild ok")]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .chat_commit(
                    "thr-a-side",
                    &json!({
                        "thread": {
                            "thread_id": "thr-a-side",
                            "title": "Side A",
                            "mode": "src",
                            "side_chat": {
                                "parent_task_id": "task-a",
                                "bound_run_id": "run-a-1"
                            },
                            "state": {"status": "idle"}
                        },
                        "messages": [],
                        "turns": [],
                        "_pending_events": [mk_event("thr-a-side", 1, "e-a-4", "side ok")]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .chat_commit(
                    "thr-b-main",
                    &json!({
                        "thread": {
                            "thread_id": "thr-b-main",
                            "title": "TASK_B_THREAD_MARKER",
                            "mode": "src",
                            "state": {"status": "idle"}
                        },
                        "messages": [{"text": "TASK_B_THREAD_MARKER"}],
                        "turns": [],
                        "_pending_events": [mk_event("thr-b-main", 1, "e-b-1", "TASK_B_EVENT_MARKER")]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            std::fs::write(
                dir.join("desktop-startup.log"),
                format!("boot ok\nAuthorization: Bearer {secret_bearer}\nkey={secret_sk}\ntoken={secret_ghp}\n"),
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
            std::fs::create_dir_all(dir.join("runner"))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            std::fs::write(
                dir.join("runner/runner.log"),
                format!("proxy=https://alice:{secret_pass}@example.com/path\n"),
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

            prop_assert!(matches!(
                build_debug_archive(&store, Some(&dir), "nonexistent-task"),
                Err(DebugExportError::NotFound(_))
            ));

            let archive = build_debug_archive(&store, Some(&dir), "task-a")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(&archive.bytes));
            let mut tar_in = tar::Archive::new(gz);
            let mut entries = std::collections::BTreeMap::<String, String>::new();
            for entry in tar_in
                .entries()
                .map_err(|e| TestCaseError::fail(e.to_string()))?
            {
                let mut entry = entry.map_err(|e| TestCaseError::fail(e.to_string()))?;
                let path = entry
                    .path()
                    .map_err(|e| TestCaseError::fail(e.to_string()))?
                    .to_string_lossy()
                    .into_owned();
                let mut text = String::new();
                entry
                    .read_to_string(&mut text)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                entries.insert(path, text);
            }

            for expected_file in [
                "summary.json",
                "src_documents.json",
                "conversation_threads.json",
                "chat_events.jsonl",
                "related_documents.json",
                "desktop-startup-tail.log",
                "runner-tail.log",
            ] {
                prop_assert!(
                    entries.contains_key(expected_file),
                    "missing archive entry {expected_file}"
                );
            }

            for (name, content) in &entries {
                for secret in [
                    &secret_bearer,
                    &secret_sk,
                    &secret_ghp,
                    &secret_pass,
                    &secret_api_key,
                    &secret_evt_tok,
                ] {
                    prop_assert!(
                        !content.contains(secret),
                        "secret leaked in {name}"
                    );
                }
                for foreign in [
                    "task-b",
                    "TASK_B_TITLE_MARKER",
                    "TASK_B_ONLY_MARKER",
                    "TASK_B_THREAD_MARKER",
                    "TASK_B_EVENT_MARKER",
                    "TASK_B_RUN_MARKER",
                ] {
                    prop_assert!(
                        !content.contains(foreign),
                        "foreign task marker {foreign} leaked in {name}"
                    );
                }
            }

            let src_docs: Value = serde_json::from_str(&entries["src_documents.json"])
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            for col in [
                "src_tasks",
                "src_live_records",
                "src_task_events",
                "src_source_watermarks",
                "src_domain_outbox",
                "src_domain_effect_receipts",
            ] {
                prop_assert!(src_docs[col].is_array() && !src_docs[col].as_array().unwrap().is_empty());
            }
            let traffic = &src_docs["src_live_records"][0]["value"]["values"]["payload"];
            prop_assert_eq!(traffic["usage"]["input_tokens"].as_u64(), Some(input_tokens));
            prop_assert_eq!(traffic["usage"]["output_tokens"].as_u64(), Some(output_tokens));
            let truncated_body = traffic["body"].as_str().unwrap_or("");
            prop_assert!(truncated_body.contains("...<truncated:"));
            prop_assert_eq!(traffic["headers"][0][1].as_str(), Some("<REDACTED>"));
            prop_assert_eq!(traffic["headers"][1][1].as_str(), Some("safe-header"));

            let threads: Value = serde_json::from_str(&entries["conversation_threads.json"])
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            for tid in ["thr-a-main", "thr-a-child", "thr-a-grandchild", "thr-a-side"] {
                prop_assert!(threads[tid].is_object(), "missing thread {tid}");
            }
            prop_assert!(threads["thr-b-main"].is_null());
            let main_msg = threads["thr-a-main"]["messages"][0]["text"].as_str().unwrap_or("");
            prop_assert_eq!(main_msg.chars().count(), 4096 + extra_chars);

            let mut prev_seq = -1i64;
            let mut event_tids = std::collections::BTreeSet::new();
            for line in entries["chat_events.jsonl"].lines() {
                let row: Value = serde_json::from_str(line)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let seq = row["seq"].as_i64().unwrap_or(-1);
                prop_assert!(seq > prev_seq);
                prev_seq = seq;
                if let Some(tid) = row["thread_id"].as_str() {
                    event_tids.insert(tid.to_owned());
                }
            }
            prop_assert_eq!(event_tids.len(), 4);

            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_debug_archive_omits_streaming_deltas_and_caps_event_payloads",
        (1usize..=4, 1usize..=4, 1usize..=4, 9000usize..=11000),
        |(msg_deltas, partial_reasonings, agent_deltas, big_len)| {
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "src_tasks",
                    "task-delta",
                    &json!({
                        "task_id": "task-delta",
                        "title": "delta filter test",
                        "binding": {"thread_id": "thr-delta"}
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let mut pending = Vec::new();
            let mut sseq = 1i64;
            for i in 0..msg_deltas {
                pending.push(json!({
                    "event_type": "core.message.delta",
                    "event_id": format!("md-{i}"),
                    "stream_seq": sseq,
                    "aggregate_id": "thr-delta",
                    "payload": {"turn_id": "t1", "text": "tok"}
                }));
                sseq += 1;
            }
            for i in 0..partial_reasonings {
                pending.push(json!({
                    "event_type": "core.reasoning.summary",
                    "event_id": format!("pr-{i}"),
                    "stream_seq": sseq,
                    "aggregate_id": "thr-delta",
                    "payload": {"turn_id": "t1", "text": "think", "partial": true}
                }));
                sseq += 1;
            }
            for i in 0..agent_deltas {
                pending.push(json!({
                    "event_type": "core.agent.event",
                    "event_id": format!("ad-{i}"),
                    "stream_seq": sseq,
                    "aggregate_id": "thr-delta",
                    "payload": {"turn_id": "t1", "event": {"type": "delta", "text": "x"}}
                }));
                sseq += 1;
            }
            pending.push(json!({
                "event_type": "core.reasoning.summary",
                "event_id": "rs-final",
                "stream_seq": sseq,
                "aggregate_id": "thr-delta",
                "payload": {"turn_id": "t1", "text": "final reasoning", "partial": false}
            }));
            sseq += 1;
            pending.push(json!({
                "event_type": "core.tool.completed",
                "event_id": "tc-1",
                "stream_seq": sseq,
                "aggregate_id": "thr-delta",
                "payload": {"turn_id": "t1", "tool_name": "shell", "output": "A".repeat(big_len)}
            }));
            sseq += 1;
            pending.push(json!({
                "event_type": "core.message.completed",
                "event_id": "mc-1",
                "stream_seq": sseq,
                "aggregate_id": "thr-delta",
                "payload": {"turn_id": "t1", "text": "done"}
            }));

            store
                .chat_commit(
                    "thr-delta",
                    &json!({
                        "thread": {"thread_id": "thr-delta", "title": "delta", "mode": "src", "state": {"status": "idle"}},
                        "messages": [],
                        "turns": [],
                        "_pending_events": pending
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let archive = build_debug_archive(&store, None, "task-delta")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(&archive.bytes));
            let mut tar_in = tar::Archive::new(gz);
            let mut entries = std::collections::BTreeMap::<String, String>::new();
            for entry in tar_in
                .entries()
                .map_err(|e| TestCaseError::fail(e.to_string()))?
            {
                let mut entry = entry.map_err(|e| TestCaseError::fail(e.to_string()))?;
                let path = entry
                    .path()
                    .map_err(|e| TestCaseError::fail(e.to_string()))?
                    .to_string_lossy()
                    .into_owned();
                let mut text = String::new();
                entry
                    .read_to_string(&mut text)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                entries.insert(path, text);
            }

            let summary: Value = serde_json::from_str(&entries["summary.json"])
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(summary["chat_event_count"].as_u64(), Some(3));
            prop_assert_eq!(
                summary["omitted_streaming_events"]["message_deltas"].as_u64(),
                Some(msg_deltas as u64)
            );
            prop_assert_eq!(
                summary["omitted_streaming_events"]["partial_reasoning"].as_u64(),
                Some(partial_reasonings as u64)
            );
            prop_assert_eq!(
                summary["omitted_streaming_events"]["agent_deltas"].as_u64(),
                Some(agent_deltas as u64)
            );

            let lines: Vec<Value> = entries["chat_events.jsonl"]
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            prop_assert_eq!(lines.len(), 3);
            let tool_out = lines[1]["payload"]["payload"]["output"].as_str().unwrap_or("");
            prop_assert!(tool_out.contains("...<truncated:"));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_project_memory_normalizes_escaped_newlines",
        (
            "[a-zA-Z0-9\u{4e00}-\u{9fff} ]{1,20}",
            "[a-zA-Z0-9\u{4e00}-\u{9fff} ]{1,20}",
            "[a-zA-Z0-9\u{4e00}-\u{9fff} ]{1,20}",
        ),
        |(a, b, c)| {
            let input = format!("{a}\\n{b}\\r\\n{c}");
            let normalized = muteki_server::runs::src_api::normalize_project_memory_text(&input);
            prop_assert_eq!(&normalized, &format!("{a}\n{b}\n{c}"));
            prop_assert_eq!(
                muteki_server::runs::src_api::normalize_project_memory_text(&normalized),
                normalized
            );
            let doubled = format!("{a}\\\\n{b}");
            prop_assert_eq!(
                muteki_server::runs::src_api::normalize_project_memory_text(&doubled),
                doubled
            );
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "local_pi_challenge_brief_is_invariant_across_state_card_mutations",
        (
            "[a-zA-Z0-9 _-]{1,24}",
            "[a-zA-Z0-9 _-]{1,40}",
            "[a-zA-Z0-9 _-]{1,40}",
        ),
        |(name, card_v1, card_v2)| {
            let dir = reset_case_dir(&prop_root.path().join("local_pi_brief"))?;
            let work = dir.join("work");
            std::fs::create_dir_all(&work).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let run_doc = json!({
                "name": name,
                "category": "web",
                "description": "static description",
                "flag_format": "flag{...}",
                "target": "http://127.0.0.1:8080",
            });
            let before =
                muteki_server::runs::local_pi::build_stable_challenge_brief(&run_doc, &dir);
            std::fs::write(work.join("STATE_CARD.md"), &card_v1)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let after_v1 =
                muteki_server::runs::local_pi::build_stable_challenge_brief(&run_doc, &dir);
            std::fs::write(work.join("STATE_CARD.md"), &card_v2)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let after_v2 =
                muteki_server::runs::local_pi::build_stable_challenge_brief(&run_doc, &dir);
            prop_assert_eq!(&before, &after_v1);
            prop_assert_eq!(&before, &after_v2);
            prop_assert!(!before.contains("STATE_CARD.md"));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "capability_gateway_tool_schema_canonicalization_is_order_independent",
        ("[a-z]{2,8}", "[a-z]{2,8}", "[a-z]{2,8}"),
        |(k1, k2, k3)| {
            prop_assume!(k1 != k2 && k2 != k3 && k1 != k3);
            let mut props_a = serde_json::Map::new();
            props_a.insert(k1.clone(), json!({"type": "string", "description": "a"}));
            props_a.insert(k2.clone(), json!({"description": "b", "type": "integer"}));
            props_a.insert(k3.clone(), json!({"type": "boolean"}));
            let mut props_b = serde_json::Map::new();
            props_b.insert(k3, json!({"type": "boolean"}));
            props_b.insert(k1, json!({"description": "a", "type": "string"}));
            props_b.insert(k2, json!({"type": "integer", "description": "b"}));

            let schema_a = json!({"type": "object", "properties": props_a, "required": []});
            let schema_b = json!({"properties": props_b, "type": "object", "$schema": "http://json-schema.org/draft-07/schema#"});
            let norm_a = muteki_server::capability_gateway::canonical_tool_input_schema(&schema_a);
            let norm_b = muteki_server::capability_gateway::canonical_tool_input_schema(&schema_b);
            prop_assert_eq!(norm_a.to_string(), norm_b.to_string());
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "workspace_preview_opens_only_recorded_external_reads",
        ("[a-z][a-z0-9_-]{2,10}", "[a-z][a-z0-9_-]{2,10}"),
        |(read_name, hidden_name)| {
            prop_assume!(read_name != hidden_name);
            let dir = reset_case_dir(&prop_root.path().join("workspace_preview"))?;
            let outside = dir.join("outside");
            std::fs::create_dir_all(&outside).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let read_file = outside.join(format!("{read_name}.txt"));
            let hidden_file = outside.join(format!("{hidden_name}.txt"));
            std::fs::write(&read_file, b"read by a tool")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            std::fs::write(&hidden_file, b"never read by a tool")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let alias = outside.join(format!("{read_name}-alias.txt"));
            std::os::unix::fs::symlink(&read_file, &alias)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let canonical = |path: &std::path::Path| {
                path.canonicalize()
                    .map_err(|e| TestCaseError::fail(e.to_string()))
            };
            let read_canonical = canonical(&read_file)?;
            let hidden_canonical = canonical(&hidden_file)?;

            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(&dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let tool_event = |eid: &str, seq: u64, input: &std::path::Path, resources: Value| {
                json!({
                    "event_type": "core.tool.completed",
                    "event_id": eid,
                    "stream_seq": seq,
                    "payload": {
                        "turn_id": "turn-1",
                        "tool_call_id": eid,
                        "name": "read",
                        "kind": "read",
                        "status": "completed",
                        "input": {"path": input.to_string_lossy()},
                        "resources": resources,
                    }
                })
            };
            store
                .chat_commit(
                    "thr-recorded",
                    &json!({
                        "thread": {"thread_id": "thr-recorded", "mode": "conversation"},
                        "_pending_events": [
                            tool_event("e-read", 1, &alias, json!([
                                {"kind": "workspace", "name": format!("{read_name}-alias.txt"),
                                 "path": alias.to_string_lossy(), "line": null}
                            ])),
                            tool_event("e-artifact", 2, &hidden_file, json!([
                                {"kind": "artifact", "name": "output.txt",
                                 "artifact_id": "art-1", "media_type": "text/plain"}
                            ])),
                        ]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .chat_commit(
                    "thr-unprojected",
                    &json!({
                        "thread": {"thread_id": "thr-unprojected", "mode": "conversation"},
                        "_pending_events": [tool_event("e-legacy", 1, &hidden_file, Value::Null)]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = muteki_server::AppState::new(store);

            let alias_request = alias.to_string_lossy().into_owned();
            let hidden_request = hidden_file.to_string_lossy().into_owned();
            let read_request = read_file.to_string_lossy().into_owned();
            prop_assert!(workspace_read_api::recorded_read(
                &state,
                "thr-recorded",
                &alias_request,
                &read_canonical
            ));
            prop_assert!(!workspace_read_api::recorded_read(
                &state,
                "thr-recorded",
                &hidden_request,
                &hidden_canonical
            ));
            prop_assert!(!workspace_read_api::recorded_read(
                &state,
                "thr-absent",
                &alias_request,
                &read_canonical
            ));
            prop_assert!(workspace_read_api::recorded_read(
                &state,
                "thr-unprojected",
                &hidden_request,
                &hidden_canonical
            ));
            prop_assert!(!workspace_read_api::recorded_read(
                &state,
                "thr-unprojected",
                &read_request,
                &read_canonical
            ));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_report_draft_normalization_canonical_and_idempotent",
        (
            "[A-Za-z0-9\u{4e00}-\u{9fff} _-]{3,40}",
            "https://[a-z]{3,12}\\.example\\.com/[a-z0-9/_-]{1,20}",
            prop_oneof![
                Just("generic-zh-v1"),
                Just("enterprise-src-v1"),
                Just("edusrc-v1"),
                Just("butian-v1"),
                Just("general_src"),
                Just("bsrc"),
            ],
            proptest::collection::vec("[A-Za-z0-9\u{4e00}-\u{9fff} _-]{4,30}", 1..5),
            prop::bool::ANY,
            prop::bool::ANY,
        ),
        |(title, target, template, steps, use_document_envelope, steps_as_string)| {
            let trimmed_title = title.trim();
            prop_assume!(!trimmed_title.is_empty());
            let clean_steps: Vec<String> = steps
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            prop_assume!(!clean_steps.is_empty());
            let steps_value = if steps_as_string {
                let joined = clean_steps
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{}) {s}", i + 1))
                    .collect::<Vec<_>>()
                    .join(" ");
                Value::String(joined)
            } else {
                Value::Array(
                    clean_steps
                        .iter()
                        .enumerate()
                        .map(|(i, s)| Value::String(format!("{}. {s}", i + 1)))
                        .collect(),
                )
            };
            let body = json!({
                "title": trimmed_title,
                "target": target,
                "scope_and_target": format!("授权域名 {target}"),
                "attacker": "未登录外部访问者",
                "overview": "搜索参数直接拼接进 eval",
                "normal_behavior": "返回普通搜索结果",
                "actual_behavior": "立即执行任意 JS",
                "steps": steps_value,
                "impact": "可窃取同源会话与 DOM 状态",
                "counter_evidence": "同站点非搜索页不受影响",
                "cvss": "CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N = 6.1",
                "remediation": "使用 RegExp 转义并移除 eval",
                "limitations": "仅验证公开搜索入口",
                "restoration": "只读验证无数据残留"
            });
            let raw = if use_document_envelope {
                json!({
                    "template": template,
                    "document": body,
                })
            } else {
                json!({
                    "title": trimmed_title,
                    "target": target,
                    "template_id": template,
                    "sections": body,
                })
            };
            let once = src_api::normalize_report_draft_payload(&raw);
            let twice = src_api::normalize_report_draft_payload(&once);
            prop_assert_eq!(&once, &twice, "normalization must be idempotent");
            prop_assert_eq!(once["title"].as_str(), Some(trimmed_title));
            prop_assert_eq!(once["target"].as_str(), Some(target.as_str()));
            let expected_template = src_api::normalize_report_template_id(template);
            prop_assert_eq!(once["template_id"].as_str(), Some(expected_template.as_str()));
            let out_steps = once["sections"]["steps"].as_array().expect("steps must be array");
            prop_assert_eq!(out_steps.len(), clean_steps.len());
            prop_assert_eq!(
                once["sections"]["preconditions"].as_str(),
                Some("未登录外部访问者")
            );
            prop_assert_eq!(
                once["sections"]["mechanism"].as_str(),
                Some("搜索参数直接拼接进 eval")
            );
            prop_assert!(
                once["sections"]["normal_vs_actual"]
                    .as_str()
                    .unwrap_or("")
                    .contains("立即执行任意 JS")
            );
            prop_assert_eq!(
                once["sections"]["cvss_vector"].as_str(),
                Some("CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N")
            );
            prop_assert!((once["sections"]["cvss_score"].as_f64().unwrap_or(0.0) - 6.1).abs() < 0.01);
            prop_assert!(
                once["sections"]["limitations"]
                    .as_str()
                    .unwrap_or("")
                    .contains("只读验证无数据残留")
            );
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_workbench_focus_request_normalization_and_validation",
        (
            prop_oneof![
                Just(("reports", "reports", "report")),
                Just(("report", "reports", "report")),
                Just(("报告", "reports", "report")),
                Just(("findings", "findings", "clue")),
                Just(("clues", "findings", "clue")),
                Just(("library", "library", "source")),
                Just(("assets", "library", "source")),
                Just(("tasks", "tasks", "task")),
                Just(("overview", "tasks", "task")),
                Just(("traffic", "traffic", "evidence")),
            ],
            "[a-z0-9_-]{3,20}",
            prop::bool::ANY,
        ),
        |((raw_ws, expected_ws, expected_kind), item_id, maximize)| {
            let focus = src_api::normalize_workbench_focus_request(&json!({
                "workspace": raw_ws,
                "ref_id": item_id,
                "maximize": maximize,
            }))
            .map_err(TestCaseError::fail)?;
            prop_assert_eq!(focus["open"].as_bool(), Some(true));
            prop_assert_eq!(focus["workspace"].as_str(), Some(expected_ws));
            prop_assert_eq!(focus["ref_kind"].as_str(), Some(expected_kind));
            prop_assert_eq!(focus["ref_id"].as_str(), Some(item_id.as_str()));
            prop_assert_eq!(focus["maximize"].as_bool(), Some(maximize));

            let shortcut = src_api::normalize_workbench_focus_request(&json!({
                "draft_id": item_id,
            }))
            .map_err(TestCaseError::fail)?;
            prop_assert_eq!(shortcut["workspace"].as_str(), Some("reports"));
            prop_assert_eq!(shortcut["ref_kind"].as_str(), Some("report"));
            prop_assert_eq!(shortcut["ref_id"].as_str(), Some(item_id.as_str()));

            let closed = src_api::normalize_workbench_focus_request(&json!({ "open": false }))
                .map_err(TestCaseError::fail)?;
            prop_assert_eq!(closed["open"].as_bool(), Some(false));

            let bad_ws = src_api::normalize_workbench_focus_request(&json!({ "workspace": "nonexistent_panel" }));
            prop_assert!(bad_ws.is_err());
            let missing_target = src_api::normalize_workbench_focus_request(&json!({ "open": true }));
            prop_assert!(missing_target.is_err());
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "pi_model_capabilities_layering_and_tagged_family_defaults",
        (
            prop_oneof![
                Just(("deepseek-v4.1-flash", true)),
                Just(("kimi-k3", true)),
                Just(("glm-5.3", false)),
                Just(("deepseek-v4-flash", false)),
            ],
            prop_oneof![Just(""), Just(":1017"), Just(":latest"), Just(":cloud")],
            131_072u64..=1_048_576u64,
            prop::bool::ANY,
        ),
        |((family, expect_vision), tag, catalog_ctx, override_text_only)| {
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let account_id = "acct-ollama-prop";
            let model_id = format!("{family}{tag}");
            store
                .put(
                    "model_catalogs",
                    "cat-prop",
                    &json!({
                        "credential_id": format!("account:{account_id}"),
                        "discovered_models": [{
                            "id": model_id,
                            "context_window": catalog_ctx,
                            "max_output_tokens": 32_768,
                            "reasoning": {"supported": true}
                        }]
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let mut row = json!({
                "id": account_id,
                "base_url": "http://127.0.0.1:11434/v1",
                "default_model": model_id,
            });
            if override_text_only {
                row["model_capabilities"] = json!({
                    &model_id: {
                        "input": ["text"],
                        "context_window": 65_536,
                        "reasoning": false
                    }
                });
            }
            let caps = runtime_credentials::pi_model_capabilities_with_catalog(
                &store,
                account_id,
                None,
                &row,
                &model_id,
            )
            .map_err(|e| TestCaseError::fail(e.message))?;
            let inputs: Vec<&str> = caps["input"]
                .as_array()
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if override_text_only {
                prop_assert_eq!(inputs, vec!["text"]);
                prop_assert_eq!(caps["context_window"].as_u64(), Some(65_536));
                prop_assert_eq!(caps["reasoning"].as_bool(), Some(false));
            } else {
                prop_assert_eq!(inputs.contains(&"image"), expect_vision);
                prop_assert_eq!(caps["context_window"].as_u64(), Some(catalog_ctx));
                prop_assert_eq!(caps["reasoning"].as_bool(), Some(true));
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "inbox_snapshot_resolves_src_task_id_for_live_src_threads_and_subagents",
        (
            "[a-z0-9]{2,8}",
            "[a-z0-9]{2,8}",
            prop::sample::select(vec!["active", "paused", "archived"]),
            any::<bool>(),
        ),
        |(live_tag, dead_tag, lifecycle_state, compact)| {
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let live_task_id = format!("task-live-{live_tag}");
            let live_main_tid = format!("thr-src-main-{live_tag}");
            let live_sub_tid = format!("thr-src-sub-{live_tag}");
            let dead_task_id = format!("task-dead-{dead_tag}");
            let dead_tid = format!("thr-src-dead-{dead_tag}");
            let chat_tid = format!("thr-chat-{live_tag}");

            store
                .put(
                    "src_tasks",
                    &live_task_id,
                    &json!({
                        "task_id": live_task_id,
                        "title": "Live SRC Task",
                        "binding": {"task_id": live_task_id, "thread_id": live_main_tid},
                        "lifecycle": {"state": lifecycle_state}
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "src_tasks",
                    &dead_task_id,
                    &json!({
                        "task_id": dead_task_id,
                        "title": "Destroyed SRC Task",
                        "binding": {"task_id": dead_task_id, "thread_id": dead_tid},
                        "lifecycle": {"state": "destroyed"}
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let mk_doc = |tid: &str, mode: &str, state: Value| {
                json!({
                    "thread": {
                        "thread_id": tid,
                        "title": tid,
                        "mode": mode,
                        "archived": false,
                        "state": state
                    },
                    "queue": [],
                    "runtime": {"adapter_id": "openai", "instance_id": "text"},
                    "messages": [],
                    "turns": [],
                    "event_seq": 1
                })
            };

            store
                .put(
                    "conversation_threads",
                    &live_main_tid,
                    &mk_doc(&live_main_tid, "src", json!({"unread": true})),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "conversation_threads",
                    &live_sub_tid,
                    &mk_doc(
                        &live_sub_tid,
                        "src",
                        json!({
                            "unread": false,
                            "lineage": {
                                "parent_thread_id": live_main_tid,
                                "root_thread_id": live_main_tid,
                                "depth": 1
                            }
                        }),
                    ),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "conversation_threads",
                    &dead_tid,
                    &mk_doc(&dead_tid, "src", json!({"unread": true})),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "conversation_threads",
                    &chat_tid,
                    &mk_doc(&chat_tid, "conversation", json!({"unread": true})),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let snap = muteki_server::chat::inbox_snapshot_from_store(
                &store, "epoch-1", "", 1, compact,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let threads = snap["threads"]
                .as_array()
                .ok_or_else(|| TestCaseError::fail("threads must be array"))?;
            let summaries = snap["summaries"]
                .as_array()
                .ok_or_else(|| TestCaseError::fail("summaries must be array"))?;

            for tid in [&live_main_tid, &live_sub_tid] {
                let t = threads
                    .iter()
                    .find(|item| item["thread_id"] == tid.as_str())
                    .ok_or_else(|| TestCaseError::fail(format!("missing thread {tid}")))?;
                let s = summaries
                    .iter()
                    .find(|item| item["thread_id"] == tid.as_str())
                    .ok_or_else(|| TestCaseError::fail(format!("missing summary {tid}")))?;
                prop_assert_eq!(t["src_task_id"].as_str(), Some(live_task_id.as_str()));
                prop_assert_eq!(t["mode"].as_str(), Some("src"));
                prop_assert_eq!(s["src_task_id"].as_str(), Some(live_task_id.as_str()));
                prop_assert_eq!(s["mode"].as_str(), Some("src"));
            }

            for tid in [&dead_tid, &chat_tid] {
                let t = threads
                    .iter()
                    .find(|item| item["thread_id"] == tid.as_str())
                    .ok_or_else(|| TestCaseError::fail(format!("missing thread {tid}")))?;
                let s = summaries
                    .iter()
                    .find(|item| item["thread_id"] == tid.as_str())
                    .ok_or_else(|| TestCaseError::fail(format!("missing summary {tid}")))?;
                prop_assert!(t["src_task_id"].is_null());
                prop_assert!(s["src_task_id"].is_null());
            }

            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_project_and_ordinary_conversation_isolation_invariants",
        ("[a-z0-9]{2,6}", "[a-z0-9]{2,6}"),
        |(tag1, tag2)| {
            let suffix = format!("{tag1}-{tag2}");
            let dir = reset_case_dir(&prop_root.path().join("src_project_isolation"))?;
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(&dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let proj1 = format!("proj1-{suffix}");
            let proj2 = format!("proj2-{suffix}");
            let chat_proj = format!("chatproj-{suffix}");

            for (pid, scope) in [(&proj1, "src"), (&proj2, "src"), (&chat_proj, "chat")] {
                store
                    .put(
                        "projects",
                        pid,
                        &json!({
                            "project_id": pid,
                            "name": pid,
                            "scope": scope
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }

            let task_a1 = format!("task-a1-{suffix}");
            let task_a2 = format!("task-a2-{suffix}");
            let task_b1 = format!("task-b1-{suffix}");
            let task_solo1 = format!("task-solo1-{suffix}");
            let task_solo2 = format!("task-solo2-{suffix}");

            let thr_a1_main = format!("thr-a1-main-{suffix}");
            let thr_a1_sub = format!("thr-a1-sub-{suffix}");
            let thr_a2_main = format!("thr-a2-main-{suffix}");
            let thr_a2_sub = format!("thr-a2-sub-{suffix}");
            let thr_a2_revoked = format!("thr-a2-rev-{suffix}");
            let thr_b1_main = format!("thr-b1-main-{suffix}");
            let thr_solo1_main = format!("thr-solo1-main-{suffix}");
            let thr_solo1_sub = format!("thr-solo1-sub-{suffix}");
            let thr_solo2_main = format!("thr-solo2-main-{suffix}");
            let thr_src_orphan = format!("thr-src-orphan-{suffix}");
            let thr_chat_main = format!("thr-chat-main-{suffix}");
            let thr_chat_child = format!("thr-chat-child-{suffix}");

            let put_task = |tid: &str, main_tid: &str, pid: Option<&str>| -> Result<(), TestCaseError> {
                store
                    .put(
                        "src_tasks",
                        tid,
                        &json!({
                            "task_id": tid,
                            "title": tid,
                            "project_id": pid,
                            "binding": {
                                "task_id": tid,
                                "thread_id": main_tid,
                                "project_id": pid,
                                "principal_id": "local-operator",
                                "revision": 1
                            },
                            "lifecycle": {"state": "active"}
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))
            };
            put_task(&task_a1, &thr_a1_main, Some(&proj1))?;
            put_task(&task_a2, &thr_a2_main, Some(&proj1))?;
            put_task(&task_b1, &thr_b1_main, Some(&proj2))?;
            put_task(&task_solo1, &thr_solo1_main, None)?;
            put_task(&task_solo2, &thr_solo2_main, None)?;

            let put_delegation = |task_id: &str,
                                  main_tid: &str,
                                  child_tid: &str,
                                  revoked_at: Value|
             -> Result<(), TestCaseError> {
                let key = format!("srec:{task_id}:src_thread_delegation:{child_tid}");
                store
                    .put(
                        "src_live_records",
                        &key,
                        &json!({
                            "version": 1,
                            "values": {
                                "record_id": child_tid,
                                "kind": "src_thread_delegation",
                                "task_id": task_id,
                                "payload": {
                                    "task_id": task_id,
                                    "main_thread_id": main_tid,
                                    "child_thread_id": child_tid,
                                    "parent_thread_id": main_tid,
                                    "profile": "readonly_analysis",
                                    "revoked_at": revoked_at
                                }
                            }
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))
            };
            put_delegation(&task_a1, &thr_a1_main, &thr_a1_sub, Value::Null)?;
            put_delegation(&task_a2, &thr_a2_main, &thr_a2_sub, Value::Null)?;
            put_delegation(
                &task_a2,
                &thr_a2_main,
                &thr_a2_revoked,
                json!("2026-01-01T00:00:00Z"),
            )?;
            put_delegation(&task_solo1, &thr_solo1_main, &thr_solo1_sub, Value::Null)?;

            let put_thread = |tid: &str,
                              mode: &str,
                              pid: Option<&str>,
                              parent: Option<&str>,
                              src_delegation: Option<(&str, &str)>|
             -> Result<(), TestCaseError> {
                let mut thread = json!({
                    "thread_id": tid,
                    "title": tid,
                    "mode": mode,
                    "project_id": pid,
                    "archived": false,
                    "updated_at": "2026-12-01T00:00:00Z",
                    "state": {
                        "status": "idle",
                        "unread": false
                    }
                });
                if let Some(p) = parent {
                    thread["state"]["lineage"] = json!({
                        "origin": "app_owned",
                        "parent_thread_id": p,
                        "root_thread_id": p,
                        "depth": 1
                    });
                }
                if let Some((task_id, main_id)) = src_delegation {
                    thread["src_delegation"] = json!({
                        "task_id": task_id,
                        "main_thread_id": main_id,
                        "parent_thread_id": main_id,
                        "profile": "readonly_analysis"
                    });
                }
                store
                    .put(
                        "conversation_threads",
                        tid,
                        &json!({
                            "thread": thread,
                            "queue": [],
                            "runtime": {"adapter_id": "openai", "instance_id": "text"},
                            "messages": [],
                            "turns": [{"turn_id": "t1", "status": "completed"}],
                            "event_seq": 1
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))
            };

            put_thread(&thr_a1_main, "src", Some(&proj1), None, None)?;
            put_thread(
                &thr_a1_sub,
                "src",
                Some(&proj1),
                Some(&thr_a1_main),
                Some((&task_a1, &thr_a1_main)),
            )?;
            put_thread(&thr_a2_main, "src", Some(&proj1), None, None)?;
            put_thread(
                &thr_a2_sub,
                "src",
                Some(&proj1),
                Some(&thr_a2_main),
                Some((&task_a2, &thr_a2_main)),
            )?;
            put_thread(
                &thr_a2_revoked,
                "src",
                Some(&proj1),
                Some(&thr_a2_main),
                Some((&task_a2, &thr_a2_main)),
            )?;
            put_thread(&thr_b1_main, "src", Some(&proj2), None, None)?;
            put_thread(&thr_solo1_main, "src", None, None, None)?;
            put_thread(
                &thr_solo1_sub,
                "src",
                None,
                Some(&thr_solo1_main),
                Some((&task_solo1, &thr_solo1_main)),
            )?;
            put_thread(&thr_solo2_main, "src", None, None, None)?;
            put_thread(&thr_src_orphan, "src", Some(&proj1), None, None)?;
            put_thread(&thr_chat_main, "conversation", Some(&chat_proj), None, None)?;
            put_thread(
                &thr_chat_child,
                "conversation",
                Some(&chat_proj),
                Some(&thr_chat_main),
                None,
            )?;

            let state = std::sync::Arc::new(muteki_server::AppState::new(store));
            state.business.mark_ready(muteki_server::business::Module::Src);
            let grant = control::Grant::standard();

            let all_threads = [
                &thr_a1_main,
                &thr_a1_sub,
                &thr_a2_main,
                &thr_a2_sub,
                &thr_a2_revoked,
                &thr_b1_main,
                &thr_solo1_main,
                &thr_solo1_sub,
                &thr_solo2_main,
                &thr_src_orphan,
                &thr_chat_main,
                &thr_chat_child,
            ];

            for target in &all_threads {
                prop_assert!(
                    control::check_target(state.as_ref(), &thr_chat_main, target, &grant).is_ok(),
                    "ordinary conversation should access {target}"
                );
            }
            let chat_scoped: std::collections::HashSet<String> =
                muteki_server::control_observer::scoped(state.as_ref(), &thr_chat_main, None)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?
                    .into_iter()
                    .filter_map(|doc| doc["thread"]["thread_id"].as_str().map(str::to_owned))
                    .collect();
            for target in &all_threads {
                prop_assert!(chat_scoped.contains(target.as_str()));
            }
            let chat_projects: std::collections::HashSet<String> =
                muteki_server::control_observer::projects(state.as_ref(), &thr_chat_main)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?["projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["id"].as_str().map(str::to_owned))
                    .collect();
            prop_assert!(chat_projects.contains(&proj1));
            prop_assert!(chat_projects.contains(&proj2));
            prop_assert!(chat_projects.contains(&chat_proj));

            let chat_candidates: std::collections::HashSet<String> =
                muteki_server::control_observe::review_candidates(&state, &thr_chat_main, &json!({}))
                    .map_err(|e| TestCaseError::fail(e.to_string()))?["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["thread_id"].as_str().map(str::to_owned))
                    .collect();
            prop_assert!(chat_candidates.contains(&thr_a1_main));
            prop_assert!(chat_candidates.contains(&thr_b1_main));
            prop_assert!(chat_candidates.contains(&thr_solo1_main));

            let fh_ok = muteki_server::control_content::file_history(
                &state,
                &thr_chat_main,
                &json!({"path": "foo.rs", "thread_id": thr_a1_main}),
            )
            .is_ok();
            prop_assert!(fh_ok);

            let chat_token = state.capability_gateway.issue(&thr_chat_main, "codex").unwrap();
            let chat_tasks: std::collections::HashSet<String> =
                muteki_server::operations_api::src_tool_query(
                    &state,
                    &chat_token,
                    &thr_chat_main,
                    "src.task.list",
                    &json!({}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["task_id"].as_str().map(str::to_owned))
                .collect();
            for tid in [&task_a1, &task_a2, &task_b1, &task_solo1, &task_solo2] {
                prop_assert!(chat_tasks.contains(tid.as_str()));
                let task_res = muteki_server::operations_api::src_tool_query(
                    &state,
                    &chat_token,
                    &thr_chat_main,
                    "src.task.get",
                    &json!({"task_id": tid}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(task_res["task_id"].as_str(), Some(tid.as_str()));
            }

            let err = control::check_target(state.as_ref(), &thr_chat_child, &thr_chat_main, &grant)
                .unwrap_err();
            prop_assert_eq!(err["code"].as_str(), Some("control.scope.ancestor_forbidden"));
            prop_assert!(control::check_target(state.as_ref(), &thr_chat_child, &thr_a1_main, &grant).is_ok());
            prop_assert!(control::check_target(state.as_ref(), &thr_chat_child, &thr_b1_main, &grant).is_ok());

            for target in [&thr_a1_main, &thr_a1_sub, &thr_a2_main, &thr_a2_sub, &thr_a2_revoked] {
                prop_assert!(
                    control::check_target(state.as_ref(), &thr_a1_main, target, &grant).is_ok(),
                    "proj1 task_a1 should access same-project thread {target}"
                );
            }
            prop_assert!(control::check_target(state.as_ref(), &thr_a1_sub, &thr_a2_main, &grant).is_ok());
            prop_assert!(control::check_target(state.as_ref(), &thr_a1_sub, &thr_a2_sub, &grant).is_ok());
            let sub_parent_err =
                control::check_target(state.as_ref(), &thr_a1_sub, &thr_a1_main, &grant).unwrap_err();
            prop_assert_eq!(sub_parent_err["code"].as_str(), Some("control.scope.ancestor_forbidden"));

            let a1_scoped: std::collections::HashSet<String> =
                muteki_server::control_observer::scoped(state.as_ref(), &thr_a1_main, None)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?
                    .into_iter()
                    .filter_map(|doc| doc["thread"]["thread_id"].as_str().map(str::to_owned))
                    .collect();
            prop_assert!(a1_scoped.contains(&thr_a2_main));
            prop_assert!(a1_scoped.contains(&thr_a2_revoked));
            prop_assert!(!a1_scoped.contains(&thr_b1_main));
            prop_assert!(!a1_scoped.contains(&thr_solo1_main));
            prop_assert!(!a1_scoped.contains(&thr_chat_main));
            prop_assert!(!a1_scoped.contains(&thr_src_orphan));

            let a1_projects: std::collections::HashSet<String> =
                muteki_server::control_observer::projects(state.as_ref(), &thr_a1_main)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?["projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["id"].as_str().map(str::to_owned))
                    .collect();
            prop_assert_eq!(a1_projects.len(), 1);
            prop_assert!(a1_projects.contains(&proj1));

            let a1_candidates: std::collections::HashSet<String> =
                muteki_server::control_observe::review_candidates(&state, &thr_a1_main, &json!({}))
                    .map_err(|e| TestCaseError::fail(e.to_string()))?["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["thread_id"].as_str().map(str::to_owned))
                    .collect();
            prop_assert!(a1_candidates.contains(&thr_a2_main));
            prop_assert!(!a1_candidates.contains(&thr_b1_main));
            prop_assert!(!a1_candidates.contains(&thr_solo1_main));
            prop_assert!(!a1_candidates.contains(&thr_chat_main));

            let a1_token = state.capability_gateway.issue(&thr_a1_main, "codex").unwrap();
            let a1_tasks: std::collections::HashSet<String> =
                muteki_server::operations_api::src_tool_query(
                    &state,
                    &a1_token,
                    &thr_a1_main,
                    "src.task.list",
                    &json!({}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["task_id"].as_str().map(str::to_owned))
                .collect();
            prop_assert_eq!(a1_tasks.len(), 2);
            prop_assert!(a1_tasks.contains(&task_a1));
            prop_assert!(a1_tasks.contains(&task_a2));

            let cross_same_proj = muteki_server::operations_api::src_tool_query(
                &state,
                &a1_token,
                &thr_a1_main,
                "src.task.get",
                &json!({"task_id": task_a2}),
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(cross_same_proj["task_id"].as_str(), Some(task_a2.as_str()));

            for blocked in [
                &thr_b1_main,
                &thr_solo1_main,
                &thr_solo2_main,
                &thr_chat_main,
                &thr_chat_child,
                &thr_src_orphan,
            ] {
                let err =
                    control::check_target(state.as_ref(), &thr_a1_main, blocked, &grant).unwrap_err();
                prop_assert_eq!(err["code"].as_str(), Some("control.scope.outside"));
                let fh_err = muteki_server::control_content::file_history(
                    &state,
                    &thr_a1_main,
                    &json!({"path": "foo.rs", "thread_id": blocked}),
                )
                .unwrap_err();
                prop_assert_eq!(fh_err["code"].as_str(), Some("control.scope.outside"));
            }
            for blocked_task in [&task_b1, &task_solo1] {
                let err = muteki_server::operations_api::src_tool_query(
                    &state,
                    &a1_token,
                    &thr_a1_main,
                    "src.task.get",
                    &json!({"task_id": blocked_task}),
                )
                .unwrap_err();
                prop_assert_eq!(err["code"].as_str(), Some("task_binding_invalid"));
            }

            prop_assert!(control::check_target(state.as_ref(), &thr_solo1_main, &thr_solo1_sub, &grant).is_ok());
            for blocked in [&thr_solo2_main, &thr_a1_main, &thr_chat_main] {
                let err =
                    control::check_target(state.as_ref(), &thr_solo1_main, blocked, &grant).unwrap_err();
                prop_assert_eq!(err["code"].as_str(), Some("control.scope.outside"));
            }
            let solo1_token = state.capability_gateway.issue(&thr_solo1_main, "codex").unwrap();
            let solo1_tasks: std::collections::HashSet<String> =
                muteki_server::operations_api::src_tool_query(
                    &state,
                    &solo1_token,
                    &thr_solo1_main,
                    "src.task.list",
                    &json!({}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["task_id"].as_str().map(str::to_owned))
                .collect();
            prop_assert_eq!(solo1_tasks.len(), 1);
            prop_assert!(solo1_tasks.contains(&task_solo1));

            let revoked_parent_err =
                control::check_target(state.as_ref(), &thr_a2_revoked, &thr_a2_main, &grant)
                    .unwrap_err();
            prop_assert_eq!(
                revoked_parent_err["code"].as_str(),
                Some("control.scope.ancestor_forbidden")
            );
            for target in [&thr_a1_main, &thr_a2_sub, &thr_chat_main] {
                let err = control::check_target(state.as_ref(), &thr_a2_revoked, target, &grant)
                    .unwrap_err();
                prop_assert_eq!(err["code"].as_str(), Some("control.scope.outside"));
            }
            for target in [&thr_a1_main, &thr_a2_main, &thr_chat_main] {
                let err = control::check_target(state.as_ref(), &thr_src_orphan, target, &grant)
                    .unwrap_err();
                prop_assert_eq!(err["code"].as_str(), Some("control.scope.outside"));
            }

            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "legacy_grants_and_surrounding_control_isolation",
        ("[a-z0-9]{2,6}", "[a-z0-9]{2,6}"),
        |(tag1, tag2)| {
            let suffix = format!("{tag1}-{tag2}");
            let dir = reset_case_dir(&prop_root.path().join("legacy_grants_isolation"))?;
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(&dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let proj1 = format!("proj1-{suffix}");
            let proj2 = format!("proj2-{suffix}");
            let chat_proj = format!("chatproj-{suffix}");
            let chat_proj2 = format!("chatproj2-{suffix}");
            for (pid, scope) in [
                (&proj1, "src"),
                (&proj2, "src"),
                (&chat_proj, "chat"),
                (&chat_proj2, "chat"),
            ] {
                store
                    .put(
                        "projects",
                        pid,
                        &json!({"project_id": pid, "name": pid, "scope": scope}),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }

            let task_a1 = format!("task-a1-{suffix}");
            let task_a2 = format!("task-a2-{suffix}");
            let task_b1 = format!("task-b1-{suffix}");
            let task_solo1 = format!("task-solo1-{suffix}");

            let thr_a1_main = format!("thr-a1-main-{suffix}");
            let thr_a1_sub = format!("thr-a1-sub-{suffix}");
            let thr_a2_main = format!("thr-a2-main-{suffix}");
            let thr_a2_sub = format!("thr-a2-sub-{suffix}");
            let thr_a2_revoked = format!("thr-a2-rev-{suffix}");
            let thr_b1_main = format!("thr-b1-main-{suffix}");
            let thr_solo1_main = format!("thr-solo1-main-{suffix}");
            let thr_src_orphan = format!("thr-src-orphan-{suffix}");
            let thr_chat_main = format!("thr-chat-main-{suffix}");
            let thr_chat_other = format!("thr-chat-other-{suffix}");

            let put_task = |tid: &str, main_tid: &str, pid: Option<&str>| -> Result<(), TestCaseError> {
                store
                    .put(
                        "src_tasks",
                        tid,
                        &json!({
                            "task_id": tid,
                            "title": tid,
                            "project_id": pid,
                            "binding": {
                                "task_id": tid,
                                "thread_id": main_tid,
                                "project_id": pid,
                                "principal_id": "local-operator",
                                "revision": 1
                            },
                            "lifecycle": {"state": "active"}
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))
            };
            put_task(&task_a1, &thr_a1_main, Some(&proj1))?;
            put_task(&task_a2, &thr_a2_main, Some(&proj1))?;
            put_task(&task_b1, &thr_b1_main, Some(&proj2))?;
            put_task(&task_solo1, &thr_solo1_main, None)?;

            let put_delegation = |task_id: &str,
                                  main_tid: &str,
                                  child_tid: &str,
                                  revoked_at: Value|
             -> Result<(), TestCaseError> {
                let key = format!("srec:{task_id}:src_thread_delegation:{child_tid}");
                store
                    .put(
                        "src_live_records",
                        &key,
                        &json!({
                            "version": 1,
                            "values": {
                                "record_id": child_tid,
                                "kind": "src_thread_delegation",
                                "task_id": task_id,
                                "payload": {
                                    "task_id": task_id,
                                    "main_thread_id": main_tid,
                                    "child_thread_id": child_tid,
                                    "parent_thread_id": main_tid,
                                    "profile": "readonly_analysis",
                                    "revoked_at": revoked_at
                                }
                            }
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))
            };
            put_delegation(&task_a1, &thr_a1_main, &thr_a1_sub, Value::Null)?;
            put_delegation(&task_a2, &thr_a2_main, &thr_a2_sub, Value::Null)?;
            put_delegation(
                &task_a2,
                &thr_a2_main,
                &thr_a2_revoked,
                json!("2026-01-01T00:00:00Z"),
            )?;

            let put_thread = |tid: &str,
                              mode: &str,
                              pid: Option<&str>,
                              parent: Option<&str>,
                              src_delegation: Option<(&str, &str)>|
             -> Result<(), TestCaseError> {
                let mut thread = json!({
                    "thread_id": tid,
                    "title": tid,
                    "mode": mode,
                    "project_id": pid,
                    "archived": false,
                    "updated_at": "2026-12-01T00:00:00Z",
                    "state": {"status": "idle", "unread": false}
                });
                if let Some(p) = parent {
                    thread["state"]["lineage"] = json!({
                        "origin": "app_owned",
                        "parent_thread_id": p,
                        "root_thread_id": p,
                        "depth": 1
                    });
                }
                if let Some((task_id, main_id)) = src_delegation {
                    thread["src_delegation"] = json!({
                        "task_id": task_id,
                        "main_thread_id": main_id,
                        "parent_thread_id": main_id,
                        "profile": "readonly_analysis"
                    });
                }
                store
                    .put(
                        "conversation_threads",
                        tid,
                        &json!({
                            "thread": thread,
                            "queue": [],
                            "runtime": {"adapter_id": "openai", "instance_id": "text"},
                            "messages": [],
                            "turns": [{"turn_id": "t1", "status": "completed"}],
                            "event_seq": 1
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))
            };

            put_thread(&thr_a1_main, "src", Some(&proj1), None, None)?;
            put_thread(
                &thr_a1_sub,
                "src",
                Some(&proj1),
                Some(&thr_a1_main),
                Some((&task_a1, &thr_a1_main)),
            )?;
            put_thread(&thr_a2_main, "src", Some(&proj1), None, None)?;
            put_thread(
                &thr_a2_sub,
                "src",
                Some(&proj1),
                Some(&thr_a2_main),
                Some((&task_a2, &thr_a2_main)),
            )?;
            put_thread(
                &thr_a2_revoked,
                "src",
                Some(&proj1),
                Some(&thr_a2_main),
                Some((&task_a2, &thr_a2_main)),
            )?;
            put_thread(&thr_b1_main, "src", Some(&proj2), None, None)?;
            put_thread(&thr_solo1_main, "src", None, None, None)?;
            put_thread(&thr_src_orphan, "src", Some(&proj1), None, None)?;
            put_thread(&thr_chat_main, "conversation", Some(&chat_proj), None, None)?;
            put_thread(&thr_chat_other, "conversation", Some(&chat_proj2), None, None)?;

            let run_ctf = format!("run-ctf-{suffix}");
            let run_a1 = format!("run-a1-{suffix}");
            let run_b1 = format!("run-b1-{suffix}");
            let comp_1 = format!("comp-1-{suffix}");
            store
                .put(
                    "runs",
                    &run_ctf,
                    &json!({"run_id": run_ctf, "title": "CTF Run", "status": "running", "category": "misc"}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "runs",
                    &run_a1,
                    &json!({"run_id": run_a1, "title": "SRC A1 Run", "src_task_id": task_a1, "bound_to_src": true, "status": "running"}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "runs",
                    &run_b1,
                    &json!({"run_id": run_b1, "title": "SRC B1 Run", "src_task_id": task_b1, "bound_to_src": true, "status": "running"}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put(
                    "competitions",
                    &comp_1,
                    &json!({"competition_id": comp_1, "name": "Comp 1", "status": "active"}),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            store
                .put(
                    "control_settings",
                    "global",
                    &json!({
                        "default_grant": {"scope": "project", "tiers": ["observe"], "categories": []},
                        "project_overrides": {
                            chat_proj.as_str(): {"scope": "project", "tiers": ["observe"], "categories": []}
                        }
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let stale_thread_doc = json!({
                "grant": {"scope": "project", "tiers": [], "categories": []},
                "requests": [],
                "references": [],
                "review": null,
                "self_settle": null,
                "lifecycle": {}
            });
            for tid in [&thr_chat_main, &thr_a1_main] {
                store
                    .put("control_threads", tid, &stale_thread_doc)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }

            let state = std::sync::Arc::new(muteki_server::AppState::new(store));
            state.business.mark_ready(muteki_server::business::Module::Src);

            for tid in [&thr_chat_main, &thr_a1_main] {
                let (eff, _) = control::effective(state.as_ref(), tid)
                    .map_err(|(_, b)| TestCaseError::fail(b.0.to_string()))?;
                let (inh, _) = control::inherited_grant(state.as_ref(), tid)
                    .map_err(|(_, b)| TestCaseError::fail(b.0.to_string()))?;
                let standard = control::Grant::standard();
                prop_assert_eq!(eff, standard.clone());
                prop_assert_eq!(inh, standard);
            }

            rt.block_on(async {
                for target in [
                    &thr_chat_other,
                    &thr_a1_main,
                    &thr_a1_sub,
                    &thr_b1_main,
                    &thr_solo1_main,
                ] {
                    let arg = json!({"thread_id": target});
                    let res = control_api::implemented(&state, &thr_chat_main, "muteki_get_thread", &arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_get_thread"))?;
                    let ok = res.is_ok();
                    prop_assert!(ok, "ordinary chat get_thread failed for {target}: {:?}", res);
                }
                for target in [&thr_a2_main, &thr_a2_sub] {
                    let arg = json!({"thread_id": target});
                    let res = control_api::implemented(&state, &thr_a1_main, "muteki_get_thread", &arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_get_thread"))?;
                    let ok = res.is_ok();
                    prop_assert!(ok, "same-project get_thread failed for {target}: {:?}", res);
                }
                for blocked in [&thr_b1_main, &thr_chat_main, &thr_solo1_main] {
                    let arg = json!({"thread_id": blocked});
                    let err = control_api::implemented(&state, &thr_a1_main, "muteki_get_thread", &arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_get_thread"))?
                        .unwrap_err();
                    prop_assert_eq!(err["code"].as_str(), Some("control.scope.outside"));
                }
                for broken in [&thr_a2_revoked, &thr_src_orphan] {
                    let self_arg = json!({"thread_id": "self"});
                    let self_ok = control_api::implemented(&state, broken, "muteki_get_thread", &self_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_get_thread"))?
                        .is_ok();
                    prop_assert!(self_ok);
                    let cross_arg = json!({"thread_id": thr_a1_main});
                    let cross_err = control_api::implemented(&state, broken, "muteki_get_thread", &cross_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_get_thread"))?
                        .unwrap_err();
                    prop_assert_eq!(cross_err["code"].as_str(), Some("control.scope.outside"));
                }

                let list_arg = json!({"include_worktree": true});
                let list_res = control_api::implemented(&state, &thr_chat_main, "muteki_list_threads", &list_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_list_threads"))?;
                let list_ok = list_res.is_ok();
                prop_assert!(list_ok, "list_threads include_worktree failed: {:?}", list_res);

                let rev_arg = json!({});
                let rev_res = control_api::implemented(&state, &thr_chat_main, "muteki_review_candidates", &rev_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_review_candidates"))?;
                let rev_ok = rev_res.is_ok();
                prop_assert!(rev_ok, "review_candidates failed: {:?}", rev_res);

                let nw_chat_arg = json!({"thread_ids": [thr_chat_other, thr_a1_main], "events": ["idle"]});
                let nw_chat = control_api::implemented(&state, &thr_chat_main, "muteki_notify_when", &nw_chat_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_notify_when"))?
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let nw_chat_skipped_empty = nw_chat["skipped"].as_array().is_some_and(Vec::is_empty);
                prop_assert!(nw_chat_skipped_empty);
                let nw_chat_ids: std::collections::HashSet<String> = nw_chat["thread_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                prop_assert!(nw_chat_ids.contains(&thr_chat_other));
                prop_assert!(nw_chat_ids.contains(&thr_a1_main));

                let nw_src_arg = json!({"thread_ids": [thr_a2_main, thr_b1_main, thr_chat_main], "events": ["idle"]});
                let nw_src = control_api::implemented(&state, &thr_a1_main, "muteki_notify_when", &nw_src_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_notify_when"))?
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let nw_src_ids: std::collections::HashSet<String> = nw_src["thread_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                let nw_src_skipped: std::collections::HashSet<String> = nw_src["skipped"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["target"].as_str().map(str::to_owned))
                    .collect();
                prop_assert!(nw_src_ids.contains(&thr_a2_main));
                prop_assert!(nw_src_skipped.contains(&thr_b1_main));
                prop_assert!(nw_src_skipped.contains(&thr_chat_main));

                for target in [&thr_chat_other, &thr_a1_main, &thr_b1_main] {
                    let ref_arg = json!({"thread_id": target, "reason": "check"});
                    let ref_ok = control_api::implemented(&state, &thr_chat_main, "muteki_reference", &ref_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_reference"))?
                        .is_ok();
                    prop_assert!(ref_ok);

                    let upd_arg = json!({"changes": [{"thread_id": target, "op": "pin"}], "dry_run": true});
                    let upd = control_api::implemented(&state, &thr_chat_main, "muteki_update_threads", &upd_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_update_threads"))?
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    prop_assert_eq!(upd["results"][0]["outcome"].as_str(), Some("would_apply"));

                    let del_arg = json!({"thread_ids": [target], "dry_run": true});
                    let del = control_api::implemented(&state, &thr_chat_main, "muteki_delete_threads", &del_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_delete_threads"))?
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    prop_assert_eq!(del["results"][0]["outcome"].as_str(), Some("would_apply"));
                }

                let ref_same_arg = json!({"thread_id": thr_a2_main, "reason": "check"});
                let ref_same_ok = control_api::implemented(&state, &thr_a1_main, "muteki_reference", &ref_same_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_reference"))?
                    .is_ok();
                prop_assert!(ref_same_ok);
                let upd_same_arg = json!({"changes": [{"thread_id": thr_a2_main, "op": "pin"}], "dry_run": true});
                let upd_same = control_api::implemented(&state, &thr_a1_main, "muteki_update_threads", &upd_same_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_update_threads"))?
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(upd_same["results"][0]["outcome"].as_str(), Some("would_apply"));
                let del_same_arg = json!({"thread_ids": [thr_a2_main], "dry_run": true});
                let del_same = control_api::implemented(&state, &thr_a1_main, "muteki_delete_threads", &del_same_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_delete_threads"))?
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(del_same["results"][0]["outcome"].as_str(), Some("would_apply"));

                for blocked in [&thr_b1_main, &thr_chat_main] {
                    let ref_blk_arg = json!({"thread_id": blocked, "reason": "check"});
                    let ref_blk = control_api::implemented(&state, &thr_a1_main, "muteki_reference", &ref_blk_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_reference"))?
                        .unwrap_err();
                    prop_assert_eq!(ref_blk["code"].as_str(), Some("control.scope.outside"));

                    let upd_blk_arg = json!({"changes": [{"thread_id": blocked, "op": "pin"}], "dry_run": true});
                    let upd_blk = control_api::implemented(&state, &thr_a1_main, "muteki_update_threads", &upd_blk_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_update_threads"))?
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    prop_assert_eq!(upd_blk["results"][0]["outcome"].as_str(), Some("skipped"));

                    let del_blk_arg = json!({"thread_ids": [blocked], "dry_run": true});
                    let del_blk = control_api::implemented(&state, &thr_a1_main, "muteki_delete_threads", &del_blk_arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_delete_threads"))?
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    prop_assert_eq!(del_blk["results"][0]["outcome"].as_str(), Some("skipped"));
                }

                let git_chat_arg = json!({"project_id": chat_proj2, "what": "status"});
                let git_chat_err = control_api::implemented(&state, &thr_chat_main, "muteki_get_git", &git_chat_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_get_git"))?
                    .unwrap_err();
                let git_chat_msg = git_chat_err["message"].as_str().unwrap_or("");
                let git_chat_no_scope = git_chat_err["code"].as_str() != Some("control.scope.outside")
                    && !git_chat_msg.contains("outside");
                prop_assert!(git_chat_no_scope, "unexpected scope error: {:?}", git_chat_err);

                let obs_git_chat = control_observe::get_git(&state, &thr_chat_main, &git_chat_arg)
                    .await
                    .unwrap_err();
                let obs_git_no_scope = obs_git_chat["code"].as_str() != Some("control.scope.outside")
                    && !obs_git_chat["message"].as_str().unwrap_or("").contains("outside");
                prop_assert!(obs_git_no_scope, "unexpected scope error: {:?}", obs_git_chat);

                for blocked_proj in [&chat_proj, &proj2] {
                    let arg = json!({"project_id": blocked_proj, "what": "status"});
                    let err1 = control_api::implemented(&state, &thr_a1_main, "muteki_get_git", &arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_get_git"))?
                        .unwrap_err();
                    prop_assert_eq!(err1["code"].as_str(), Some("control.scope.outside"));
                    let err2 = control_observe::get_git(&state, &thr_a1_main, &arg)
                        .await
                        .unwrap_err();
                    prop_assert_eq!(err2["code"].as_str(), Some("control.scope.outside"));
                }

                let pr_chat_arg = json!({"thread_id": thr_a1_main, "key": "owner/repo#1"});
                let pr_chat_err = control_api::implemented(&state, &thr_chat_main, "muteki_get_pull_request", &pr_chat_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_get_pull_request"))?
                    .unwrap_err();
                let pr_chat_not_scope = pr_chat_err["code"].as_str() != Some("control.scope.outside")
                    && !pr_chat_err["message"].as_str().unwrap_or("").contains("outside")
                    && !pr_chat_err["message"].as_str().unwrap_or("").contains("permission");
                prop_assert!(pr_chat_not_scope, "unexpected scope/grant error: {:?}", pr_chat_err);

                let pr_src_arg = json!({"thread_id": thr_b1_main, "key": "owner/repo#1"});
                let pr_src_err = control_api::implemented(&state, &thr_a1_main, "muteki_get_pull_request", &pr_src_arg)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_get_pull_request"))?
                    .unwrap_err();
                prop_assert_eq!(pr_src_err["code"].as_str(), Some("control.scope.outside"));

                let start_non_sub = json!({
                    "subagent": false,
                    "provider": "codex",
                    "message": "hi",
                    "request_id": format!("req-1-{suffix}")
                });
                let err_non_sub = control_api::implemented(&state, &thr_a1_main, "muteki_start_thread", &start_non_sub)
                    .await
                    .ok_or_else(|| TestCaseError::fail("missing muteki_start_thread"))?
                    .unwrap_err();
                prop_assert_eq!(err_non_sub["code"].as_str(), Some("control.scope.outside"));

                for (idx, bad_proj) in [&chat_proj, &proj2].into_iter().enumerate() {
                    let arg = json!({
                        "subagent": true,
                        "project_id": bad_proj,
                        "provider": "codex",
                        "message": "hi",
                        "request_id": format!("req-p-{idx}-{suffix}")
                    });
                    let err = control_api::implemented(&state, &thr_a1_main, "muteki_start_thread", &arg)
                        .await
                        .ok_or_else(|| TestCaseError::fail("missing muteki_start_thread"))?
                        .unwrap_err();
                    prop_assert_eq!(err["code"].as_str(), Some("control.scope.outside"));
                }

                Ok::<(), TestCaseError>(())
            })?;

            let mut errs = Vec::new();
            let chat_catalog = composer::catalog(
                state.as_ref(),
                &composer::CatalogRequest {
                    engine: "claude",
                    workspace_root: "",
                    trigger: "@",
                    query: "",
                    project_id: &chat_proj,
                    current_thread_id: &thr_chat_main,
                    snapshot: None,
                },
                &mut errs,
            );
            let chat_cat_tids: std::collections::HashSet<String> = chat_catalog
                .iter()
                .filter_map(|row| row["thread_id"].as_str().map(str::to_owned))
                .collect();
            let chat_cat_ids: std::collections::HashSet<String> = chat_catalog
                .iter()
                .filter_map(|row| row["id"].as_str().map(str::to_owned))
                .collect();
            prop_assert!(chat_cat_tids.contains(&thr_chat_other));
            prop_assert!(chat_cat_tids.contains(&thr_a1_main));
            prop_assert!(chat_cat_tids.contains(&thr_b1_main));
            let ctf_run_id = format!("run:{run_ctf}");
            let comp_ref_id = format!("competition:{comp_1}");
            prop_assert!(chat_cat_ids.contains(&ctf_run_id));
            prop_assert!(chat_cat_ids.contains(&comp_ref_id));

            let chat_doc = state
                .store
                .get("conversation_threads", &thr_chat_main)
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .ok_or_else(|| TestCaseError::fail("missing chat_doc"))?;
            let chat_refs = json!([
                {"kind": "thread", "id": composer::opaque_id("thread", &thr_a1_main)},
                {"kind": "run", "id": format!("run:{run_ctf}")},
                {"kind": "run", "id": format!("run:{run_a1}")},
                {"kind": "competition", "id": format!("competition:{comp_1}")}
            ]);
            let chat_resolved = composer::resolve(state.as_ref(), "claude", "", &chat_doc, &chat_refs);
            let chat_resolved_ok = chat_resolved.is_ok();
            prop_assert!(chat_resolved_ok);

            let mut errs2 = Vec::new();
            let src_catalog = composer::catalog(
                state.as_ref(),
                &composer::CatalogRequest {
                    engine: "claude",
                    workspace_root: "",
                    trigger: "@",
                    query: "",
                    project_id: &proj1,
                    current_thread_id: &thr_a1_main,
                    snapshot: None,
                },
                &mut errs2,
            );
            let src_cat_tids: std::collections::HashSet<String> = src_catalog
                .iter()
                .filter_map(|row| row["thread_id"].as_str().map(str::to_owned))
                .collect();
            let src_cat_ids: std::collections::HashSet<String> = src_catalog
                .iter()
                .filter_map(|row| row["id"].as_str().map(str::to_owned))
                .collect();
            prop_assert!(src_cat_tids.contains(&thr_a1_sub));
            prop_assert!(src_cat_tids.contains(&thr_a2_main));
            prop_assert!(src_cat_tids.contains(&thr_a2_sub));
            for hidden_tid in [&thr_b1_main, &thr_chat_main, &thr_solo1_main] {
                prop_assert!(!src_cat_tids.contains(hidden_tid.as_str()));
            }
            let src_run_a1_id = format!("run:{run_a1}");
            let src_run_b1_id = format!("run:{run_b1}");
            for hidden_id in [&ctf_run_id, &src_run_a1_id, &src_run_b1_id, &comp_ref_id] {
                prop_assert!(!src_cat_ids.contains(hidden_id.as_str()));
            }

            let a1_doc = state
                .store
                .get("conversation_threads", &thr_a1_main)
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .ok_or_else(|| TestCaseError::fail("missing a1_doc"))?;
            let a1_allowed_refs = json!([
                {"kind": "thread", "id": composer::opaque_id("thread", &thr_a2_main)},
                {"kind": "run", "id": format!("run:{run_a1}")}
            ]);
            let a1_allowed_ok = composer::resolve(state.as_ref(), "claude", "", &a1_doc, &a1_allowed_refs).is_ok();
            prop_assert!(a1_allowed_ok);

            for bad_ref in [
                json!([{"kind": "thread", "id": composer::opaque_id("thread", &thr_b1_main)}]),
                json!([{"kind": "thread", "id": composer::opaque_id("thread", &thr_chat_main)}]),
                json!([{"kind": "run", "id": format!("run:{run_b1}")}]),
                json!([{"kind": "run", "id": format!("run:{run_ctf}")}]),
                json!([{"kind": "competition", "id": format!("competition:{comp_1}")}]),
            ] {
                let is_err = composer::resolve(state.as_ref(), "claude", "", &a1_doc, &bad_ref).is_err();
                prop_assert!(is_err);
            }

            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "muteki_channel_wire_codec_and_header_dict_roundtrip",
        (
            prop_oneof![
                Just(Method::GET),
                Just(Method::POST),
                Just(Method::PUT),
                Just(Method::PATCH),
                Just(Method::DELETE),
            ],
            prop_oneof![
                Just("/api/threads/"),
                Just("/api/runs/"),
                Just("/api/settings/"),
                Just("/api/auth/"),
                Just("/api/"),
            ],
            "[a-z0-9/_-]{0,24}",
            proptest::collection::vec(("[a-z0-9-]{1,16}", "[a-zA-Z0-9 _.:/;-]{0,32}"), 0..6),
            proptest::collection::vec(any::<u8>(), 0..384),
            any::<bool>(),
            any::<[u8; 8]>(),
        ),
        |(method, prefix, suffix, custom_hdrs, body_bytes, use_zstd, nonce)| {
            let caps = CAP_HDR_DICT | if use_zstd { CAP_ZSTD } else { 0 };
            let preface = encode_preface(caps);
            let decoded_caps = decode_preface(&preface)
                .map_err(|e| TestCaseError::fail(format!("preface decode: {e}")))?;
            prop_assert_eq!(decoded_caps, caps);

            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            headers.insert(
                axum::http::header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            );
            for (k, v) in custom_hdrs {
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(format!("x-{k}").as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    headers.insert(hn, hv);
                }
            }

            let path_and_query = format!("{prefix}{suffix}");
            let frames = vec![
                Frame {
                    stream_id: 0,
                    flags: 0,
                    body: FrameBody::Hello(HelloPayload {
                        negotiated_flags: caps,
                        max_frame_size: 16 * 1024 * 1024,
                        initial_stream_window: 2 * 1024 * 1024,
                        initial_conn_window: 8 * 1024 * 1024,
                        auth_token: Some("tok-prop".into()),
                        desktop_control_token: Some("ctrl-prop".into()),
                        peer_label: "verify-props".into(),
                    }),
                },
                Frame {
                    stream_id: 0,
                    flags: 0,
                    body: FrameBody::Ping(nonce),
                },
                Frame {
                    stream_id: 0,
                    flags: 0,
                    body: FrameBody::Pong(nonce),
                },
                Frame {
                    stream_id: 0,
                    flags: 0,
                    body: FrameBody::GoAway(GoAwayPayload {
                        last_stream_id: 11,
                        code: 0,
                        reason: "done".into(),
                    }),
                },
                Frame {
                    stream_id: 1,
                    flags: 0,
                    body: FrameBody::WindowUpdate(4096),
                },
                Frame {
                    stream_id: 1,
                    flags: FLAG_FIN,
                    body: FrameBody::OpenReq(OpenReqPayload {
                        op_kind: OpKind::Rpc,
                        method,
                        path_and_query,
                        headers: headers.clone(),
                        body: Bytes::from(body_bytes.clone()),
                    }),
                },
                Frame {
                    stream_id: 1,
                    flags: FLAG_FIN,
                    body: FrameBody::OpenRes(OpenResPayload {
                        status: StatusCode::OK,
                        headers,
                        body: Bytes::from(body_bytes.clone()),
                    }),
                },
                Frame {
                    stream_id: 3,
                    flags: FLAG_BINARY,
                    body: FrameBody::Data(Bytes::from(body_bytes)),
                },
                Frame {
                    stream_id: 3,
                    flags: 0,
                    body: FrameBody::Reset(ResetPayload {
                        code: 4,
                        message: "cancel".into(),
                    }),
                },
                Frame {
                    stream_id: 0,
                    flags: 0,
                    body: FrameBody::AuthUpdate(Some("next-token".into())),
                },
            ];

            for frame in frames {
                let (wire_dict, _, _) = encode_frame_with_stats(
                    &frame,
                    EncodeOptions {
                        use_zstd,
                        use_hdr_dict: true,
                        compressible: true,
                        max_frame_size: 16 * 1024 * 1024,
                    },
                )
                .map_err(|e| TestCaseError::fail(format!("encode dict: {e}")))?;
                let header: [u8; 9] = wire_dict[..9].try_into().unwrap();
                let (decoded, _) = decode_frame(header, &wire_dict[9..], 16 * 1024 * 1024)
                    .map_err(|e| TestCaseError::fail(format!("decode dict: {e}")))?;
                prop_assert_eq!(&decoded, &frame);

                let (wire_raw, _, _) = encode_frame_with_stats(
                    &frame,
                    EncodeOptions {
                        use_zstd: false,
                        use_hdr_dict: false,
                        compressible: false,
                        max_frame_size: 16 * 1024 * 1024,
                    },
                )
                .map_err(|e| TestCaseError::fail(format!("encode raw: {e}")))?;
                if matches!(frame.body, FrameBody::OpenReq(_) | FrameBody::OpenRes(_)) {
                    prop_assert!(wire_dict.len() <= wire_raw.len());
                }
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "muteki_channel_zstd_compression_and_incompressible_skip",
        (30usize..80usize, "[a-z0-9]{4,12}"),
        |(repeat_count, tag)| {
            let mut payload = String::from("{\"rows\":[");
            for idx in 0..repeat_count {
                if idx > 0 {
                    payload.push(',');
                }
                payload.push_str(&format!("{{\"id\":{idx},\"tag\":\"{tag}\"}}"));
            }
            payload.push_str("]}");

            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            let frame = Frame {
                stream_id: 1,
                flags: FLAG_FIN,
                body: FrameBody::OpenRes(OpenResPayload {
                    status: StatusCode::OK,
                    headers,
                    body: Bytes::from(payload),
                }),
            };
            let (wire, raw_len, wire_len) = encode_frame_with_stats(
                &frame,
                EncodeOptions {
                    use_zstd: true,
                    use_hdr_dict: true,
                    compressible: true,
                    max_frame_size: 16 * 1024 * 1024,
                },
            )
            .map_err(|e| TestCaseError::fail(format!("encode zstd: {e}")))?;
            prop_assert!(raw_len >= 512);
            prop_assert!(wire_len < raw_len);
            prop_assert_ne!(wire[1] & FLAG_COMPRESSED_ZSTD, 0);
            let header: [u8; 9] = wire[..9].try_into().unwrap();
            let (decoded, _) = decode_frame(header, &wire[9..], 16 * 1024 * 1024)
                .map_err(|e| TestCaseError::fail(format!("decode zstd: {e}")))?;
            prop_assert_eq!(decoded, frame);

            let binary_frame = Frame {
                stream_id: 3,
                flags: FLAG_BINARY,
                body: FrameBody::Data(Bytes::from(vec![0x5a; 1024])),
            };
            let (bin_wire, _, _) = encode_frame_with_stats(
                &binary_frame,
                EncodeOptions {
                    use_zstd: true,
                    use_hdr_dict: true,
                    compressible: false,
                    max_frame_size: 16 * 1024 * 1024,
                },
            )
            .map_err(|e| TestCaseError::fail(format!("encode binary: {e}")))?;
            prop_assert_eq!(bin_wire[1] & FLAG_COMPRESSED_ZSTD, 0);
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let channel_dir = prop_root.path().join("channel_engine");
    std::fs::create_dir_all(&channel_dir).expect("create channel_dir");
    let control_token = "a".repeat(64);
    let engine = rt
        .block_on(HeadlessEngine::boot(EngineConfig {
            state_dir: channel_dir.clone(),
            managed_desktop: true,
            desktop_control_token: Some(control_token),
            disable_local_runner: true,
            ..Default::default()
        }))
        .expect("boot HeadlessEngine");
    let pipe_client = engine
        .connect_in_process_pipe()
        .expect("connect_in_process_pipe");
    rt.block_on(async {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let res = pipe_client
                .request(ChannelRequest::new(Method::GET, "/api/readiness"))
                .await
                .expect("readiness request");
            let (status, _, _) = res.collect_bytes().await.expect("readiness body");
            if status == StatusCode::OK {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("HeadlessEngine readiness did not become 200 OK (last {status})");
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });

    let res = run_prop(
        "muteki_channel_in_process_pipe_and_headless_engine",
        "[a-z0-9]{1,12}",
        |req_id| {
            rt.block_on(async {
                prop_assert!(engine.mcp_port().is_some());
                let stored_port = engine
                    .state()
                    .store
                    .get("system", "port")
                    .map_err(|e| TestCaseError::fail(e.to_string()))?
                    .and_then(|v| v.as_u64());
                prop_assert_eq!(stored_port, engine.mcp_port().map(u64::from));

                let health_res = pipe_client
                    .request(
                        ChannelRequest::new(Method::GET, "/api/health")
                            .with_header(
                                HeaderName::from_static("x-request-id"),
                                HeaderValue::from_str(&req_id).unwrap(),
                            ),
                    )
                    .await
                    .map_err(|e| TestCaseError::fail(format!("pipe health: {e}")))?;
                let (status, _, _) = health_res
                    .collect_bytes()
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(status, StatusCode::OK);

                let act_res = pipe_client
                    .request(ChannelRequest::new(Method::GET, "/api/desktop/activity"))
                    .await
                    .map_err(|e| TestCaseError::fail(format!("pipe desktop activity: {e}")))?;
                let (act_status, _, act_body) = act_res
                    .collect_bytes()
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(act_status, StatusCode::OK);
                let act_json: Value = serde_json::from_slice(&act_body)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert!(act_json["active"].is_u64());

                let mut put_req = ChannelRequest::new(Method::PUT, "/api/settings/remote-channel")
                    .with_body_bytes(
                        serde_json::to_vec(&json!({
                            "enabled": true,
                            "listen": "0.0.0.0:9443",
                            "transport": "auto",
                            "public_host": null
                        }))
                        .unwrap(),
                    );
                put_req.headers.insert(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                let put_res = pipe_client
                    .request(put_req)
                    .await
                    .map_err(|e| TestCaseError::fail(format!("pipe remote-channel put: {e}")))?;
                let (put_status, _, put_body) = put_res
                    .collect_bytes()
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(put_status, StatusCode::CONFLICT);
                let put_json: Value = serde_json::from_slice(&put_body)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(put_json["error"]["code"].as_str(), Some("channel.auth_required"));

                let rtt = pipe_client
                    .ping()
                    .await
                    .map_err(|e| TestCaseError::fail(format!("pipe ping: {e}")))?;
                prop_assert!(rtt < std::time::Duration::from_secs(5));
                Ok::<(), TestCaseError>(())
            })
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let (tls_client, quic_client, ws_client, cert_fp, tls_addr, quic_addr) = rt.block_on(async {
        let cert_dir = channel_dir.join("prop-tls");
        let material = load_or_generate_cert(&cert_dir, &[]).expect("prop cert");
        let tls_listener = muteki_channel::TlsChannelListener::bind(
            "127.0.0.1:0".parse().unwrap(),
            &material,
        )
        .await
        .expect("bind tls");
        let tls_addr = tls_listener.local_addr();
        let quic_listener = muteki_channel::QuicListener::bind(
            "127.0.0.1:0".parse().unwrap(),
            &material,
        )
        .expect("bind quic");
        let quic_addr = quic_listener.local_addr();

        let ws_tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ws");
        let ws_addr = ws_tcp.local_addr().expect("ws local_addr");
        let router = engine.router().clone();
        tokio::spawn(async move {
            let _ = axum::serve(
                ws_tcp,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let handler_tls = std::sync::Arc::new(muteki_server::channel_server::ServerChannelHandler::new(
            engine.router().clone(),
            engine.state().clone(),
            engine.access().clone(),
        ));
        tokio::spawn(async move {
            while let Ok((stream, peer)) = tls_listener.accept().await {
                let h = handler_tls.clone();
                tokio::spawn(async move {
                    let _ = muteki_channel::Server::serve(
                        stream,
                        h,
                        muteki_channel::ServerConfig {
                            transport: "tls",
                            peer_addr: Some(peer),
                            ..Default::default()
                        },
                    )
                    .await;
                });
            }
        });

        let handler_quic = std::sync::Arc::new(muteki_server::channel_server::ServerChannelHandler::new(
            engine.router().clone(),
            engine.state().clone(),
            engine.access().clone(),
        ));
        tokio::spawn(async move {
            while let Ok((stream, peer)) = quic_listener.accept().await {
                let h = handler_quic.clone();
                tokio::spawn(async move {
                    let _ = muteki_channel::Server::serve(
                        stream,
                        h,
                        muteki_channel::ServerConfig {
                            transport: "quic",
                            peer_addr: Some(peer),
                            ..Default::default()
                        },
                    )
                    .await;
                });
            }
        });

        let tls_ep = ChannelEndpoint::Tls {
            host: "127.0.0.1".into(),
            port: tls_addr.port(),
            pin_sha256: Some(material.fingerprint_sha256),
        };
        let tls_client = connect_endpoint(&tls_ep, ConnectOptions::default())
            .await
            .expect("connect tls with pin");

        let quic_ep = ChannelEndpoint::Quic {
            host: "127.0.0.1".into(),
            port: quic_addr.port(),
            pin_sha256: Some(material.fingerprint_sha256),
        };
        let quic_client = connect_endpoint(&quic_ep, ConnectOptions::default())
            .await
            .expect("connect quic with pin");

        let ws_ep = ChannelEndpoint::Ws {
            url: format!("ws://127.0.0.1:{}/api/channel", ws_addr.port()),
        };
        let ws_client = connect_endpoint(&ws_ep, ConnectOptions::default())
            .await
            .expect("connect ws channel");

        (
            tls_client,
            quic_client,
            ws_client,
            material.fingerprint_sha256,
            tls_addr,
            quic_addr,
        )
    });

    rt.block_on(async {
        let mut wrong_pin = cert_fp;
        wrong_pin[0] ^= 0xff;
        let bad_tls = ChannelEndpoint::Tls {
            host: "127.0.0.1".into(),
            port: tls_addr.port(),
            pin_sha256: Some(wrong_pin),
        };
        assert!(connect_endpoint(&bad_tls, ConnectOptions::default()).await.is_err());

        let bad_quic = ChannelEndpoint::Quic {
            host: "127.0.0.1".into(),
            port: quic_addr.port(),
            pin_sha256: Some(wrong_pin),
        };
        assert!(connect_endpoint(&bad_quic, ConnectOptions::default()).await.is_err());
    });

    let res = run_prop(
        "muteki_channel_tls_quic_ws_byte_stream_roundtrip",
        "[a-z0-9_-]{1,24}",
        |req_id| {
            rt.block_on(async {
                for (client, expected_transport) in [
                    (&tls_client, "tls"),
                    (&quic_client, "quic"),
                    (&ws_client, "ws"),
                ] {
                    prop_assert_eq!(client.stats().transport, expected_transport);
                    let res = client
                        .request(
                            ChannelRequest::new(Method::GET, "/api/auth/status").with_header(
                                HeaderName::from_static("x-request-id"),
                                HeaderValue::from_str(&req_id).unwrap(),
                            ),
                        )
                        .await
                        .map_err(|e| TestCaseError::fail(format!("{expected_transport} req: {e}")))?;
                    let (status, _, body) = res
                        .collect_bytes()
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    prop_assert_eq!(status, StatusCode::OK);
                    let v: Value = serde_json::from_slice(&body)
                        .map_err(|e| TestCaseError::fail(e.to_string()))?;
                    prop_assert_eq!(v["auth_required"].as_bool(), Some(false));
                }
                Ok::<(), TestCaseError>(())
            })
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    rt.block_on(async {
        let _ = pipe_client.close().await;
        let _ = tls_client.close().await;
        let _ = quic_client.close().await;
        let _ = ws_client.close().await;
        engine.shutdown().await;
    });

    let res = run_prop(
        "src_pentest_wildcard_and_excluded_scope",
        ("[a-z]{3,8}", "[a-z]{2,6}"),
        |(sub, tail)| {
            let url = format!("https://{sub}.example.com/api/{tail}");
            let excluded_url = format!("https://admin.example.com/{tail}");
            let excluded_path = format!("https://{sub}.example.com/pay/checkout");
            let excluded_rel_path = format!("https://{sub}.example.com/secret/{tail}");
            let excluded_prefix_star = format!("https://app.example.com/blocked/{tail}");
            let contract = muteki_server::runs::pentest::compile_src_contract_with_options(
                "Verify wildcard and excluded rules",
                "https://app.example.com/",
                &["https://*.example.com".to_owned()],
                &[
                    "https://admin.example.com".to_owned(),
                    "*.example.com/pay/".to_owned(),
                    "/secret/*".to_owned(),
                    "https://app.example.com/blocked/*".to_owned(),
                ],
                &["https://app.example.com/".to_owned()],
                &[],
                &[],
                &Value::Null,
            )
            .map_err(TestCaseError::fail)?;
            prop_assert!(muteki_server::runs::pentest::in_scope_url(&url, &contract));
            prop_assert!(!muteki_server::runs::pentest::in_scope_url(&excluded_url, &contract));
            prop_assert!(!muteki_server::runs::pentest::in_scope_url(&excluded_path, &contract));
            prop_assert!(!muteki_server::runs::pentest::in_scope_url(&excluded_rel_path, &contract));
            prop_assert!(!muteki_server::runs::pentest::in_scope_url(&excluded_prefix_star, &contract));
            prop_assert!(!muteki_server::runs::pentest::in_scope_url(
                "https://evil.org/api",
                &contract
            ));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_dynamic_delta_lossless_and_redacted",
        proptest::collection::vec(proptest::char::range('a', 'z'), 4200..4500),
        |chars| {
            let dir = reset_case_dir(&prop_root.path().join("src_dynamic_delta"))?;
            let state_dir = dir
                .canonicalize()
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(state_dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = std::sync::Arc::new(muteki_server::AppState::new(store));
            state
                .business
                .mark_ready(muteki_server::business::Module::Chat);
            state
                .business
                .mark_ready(muteki_server::business::Module::Src);
            let long_text: String = chars.into_iter().collect();
            rt.block_on(async {
                let resp = src_api::create_task(
                    axum::extract::State(state.clone()),
                    axum::Json(json!({
                        "title": "Lossless Delta",
                        "goal": "Verify lossless snapshot",
                        "authorization": { "targets": ["https://*.example.com"] },
                        "idempotency_key": "prop-lossless-delta"
                    })),
                )
                .await;
                let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let created: Value = serde_json::from_slice(&body_bytes)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let tid = created["output"]["thread_id"]
                    .as_str()
                    .ok_or_else(|| TestCaseError::fail("missing thread_id"))?;
                let task_id = created["output"]["task_id"]
                    .as_str()
                    .ok_or_else(|| TestCaseError::fail("missing task_id"))?;
                let _ = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.project.memory.save",
                    &json!({
                        "preferences": long_text[..2100],
                        "notes": long_text,
                        "mode": "replace"
                    }),
                )
                .await;
                let proxy = src_api::ensure_task_execution_proxy(state.clone(), task_id, false)
                    .await
                    .map_err(TestCaseError::fail)?;
                let secret_pass = proxy["proxy_password"].as_str().unwrap_or("").to_owned();
                let mut slot = json!({});
                let delta = src_api::src_turn_context_delta(state.as_ref(), tid, &mut slot)
                    .ok_or_else(|| TestCaseError::fail("expected dynamic snapshot"))?;
                assert!(delta.0.contains(&long_text[..2100]));
                assert!(!delta.0.contains('…'));
                assert!(delta.0.contains("sha256:"));
                if !secret_pass.is_empty() {
                    assert!(!delta.0.contains(&secret_pass));
                }
                Ok(())
            })
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_once(
        "src_graph_and_finding_provenance_enforced",
        || {
            let dir = reset_case_dir(&prop_root.path().join("src_graph_provenance"))?;
            let state_dir = dir
                .canonicalize()
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let store = Store::open(state_dir.join("muteki.sqlite"))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(state_dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = std::sync::Arc::new(muteki_server::AppState::new(store));
            state
                .business
                .mark_ready(muteki_server::business::Module::Chat);
            state
                .business
                .mark_ready(muteki_server::business::Module::Src);
            rt.block_on(async {
                let created_resp = src_api::create_task(
                    axum::extract::State(state.clone()),
                    axum::Json(json!({
                        "title": "Provenance Graph Test",
                        "goal": "Verify graph and finding provenance",
                        "authorization": { "targets": ["https://app.example.com/"] },
                        "idempotency_key": "prop-provenance-1"
                    })),
                )
                .await;
                let created: Value = serde_json::from_slice(
                    &axum::body::to_bytes(created_resp.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let task_id = created["output"]["task_id"]
                    .as_str()
                    .ok_or_else(|| TestCaseError::fail("missing task_id"))?;
                let tid = created["output"]["thread_id"]
                    .as_str()
                    .ok_or_else(|| TestCaseError::fail("missing thread_id"))?;

                let providers_res = control_api::providers(&state, tid, &json!({
                    "include_models": false
                }))
                .await
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                for p in providers_res["providers"].as_array().into_iter().flatten() {
                    assert!(p.get("models").is_none());
                    for prof in p["profiles"].as_array().into_iter().flatten() {
                        assert!(prof.get("models").is_none());
                    }
                    for r in p["runtimes"].as_array().into_iter().flatten() {
                        assert!(r.get("models").is_none());
                    }
                }
                for r in providers_res["runtimes"].as_array().into_iter().flatten() {
                    assert!(r.get("models").is_none());
                }

                let unverified_fact = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.graph.commit",
                    &json!({ "kind": "fact", "text": "Unbacked fact" }),
                )
                .await;
                assert_eq!(unverified_fact.status(), axum::http::StatusCode::OK);
                let unverified_fact_json: Value = serde_json::from_slice(
                    &axum::body::to_bytes(unverified_fact.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                assert_eq!(unverified_fact_json["state"].as_str(), Some("failed"));
                assert_eq!(
                    unverified_fact_json["error"]["code"].as_str(),
                    Some("src.graph_unverified_fact")
                );

                let bad_claim = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.finding.claim.create",
                    &json!({ "text": "Bad status", "status": "confirmed" }),
                )
                .await;
                assert_eq!(bad_claim.status(), axum::http::StatusCode::BAD_REQUEST);

                use base64::Engine;
                let fake_bytes = b"subagent report claim";
                let fake_sha = format!("{:x}", Sha256::digest(fake_bytes));
                let fake_aid = "sart_subagent_fake";
                state
                    .store
                    .put(
                        "src_artifacts",
                        &format!("{task_id}:{fake_aid}"),
                        &json!({
                            "artifact_id": fake_aid,
                            "version": 1,
                            "task_id": task_id,
                            "size": fake_bytes.len(),
                            "sha256": fake_sha,
                            "name": "report-result.json",
                            "media_type": "text/plain",
                            "source_kind": "subagent_report",
                            "data": base64::engine::general_purpose::STANDARD.encode(fake_bytes),
                        }),
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let rejected_self = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.finding.claim.create",
                    &json!({
                        "text": "Self reported vuln",
                        "status": "observed",
                        "idempotency_key": "prop-claim-self",
                        "evidence_refs": [{
                            "artifact_id": fake_aid,
                            "task_id": task_id,
                            "version": 1,
                            "media_type": "text/plain",
                            "size": fake_bytes.len(),
                            "sha256": fake_sha
                        }]
                    }),
                )
                .await;
                assert_eq!(rejected_self.status(), axum::http::StatusCode::OK);
                let rejected_self_json: Value = serde_json::from_slice(
                    &axum::body::to_bytes(rejected_self.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                assert_eq!(rejected_self_json["state"].as_str(), Some("failed"));
                assert_eq!(
                    rejected_self_json["error"]["code"].as_str(),
                    Some("src.finding_unverified_provenance")
                );

                let req_wire = b"GET /api/item HTTP/1.1\r\nHost: app.example.com\r\n\r\n";
                let resp_wire = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nokay";
                let ex_resp = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.exchange.record",
                    &json!({
                        "source_kind": "http_send",
                        "actor_ref": "prop-worker",
                        "observed_url": "https://app.example.com/api/item",
                        "method": "GET",
                        "status_code": 200,
                        "capture_state": "complete",
                        "request_raw_b64": base64::engine::general_purpose::STANDARD.encode(req_wire),
                        "response_raw_b64": base64::engine::general_purpose::STANDARD.encode(resp_wire)
                    }),
                )
                .await;
                assert_eq!(ex_resp.status(), axum::http::StatusCode::OK);
                let ex_json: Value = serde_json::from_slice(
                    &axum::body::to_bytes(ex_resp.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let eid = ex_json["output"]["exchange_id"]
                    .as_str()
                    .ok_or_else(|| TestCaseError::fail("missing exchange_id"))?;

                let graph_ok = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.graph.commit",
                    &json!({
                        "kind": "fact",
                        "title": "Observed API",
                        "text": "GET /api/item returned 200",
                        "exchange_ids": [eid]
                    }),
                )
                .await;
                assert_eq!(graph_ok.status(), axum::http::StatusCode::OK);
                let graph_ok_json: Value = serde_json::from_slice(
                    &axum::body::to_bytes(graph_ok.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                assert_eq!(graph_ok_json["state"].as_str(), Some("completed"));

                let claim_ok = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.finding.claim.create",
                    &json!({
                        "text": "Observed endpoint exposure",
                        "status": "observed",
                        "idempotency_key": "prop-claim-ok",
                        "exchange_ids": [eid]
                    }),
                )
                .await;
                assert_eq!(claim_ok.status(), axum::http::StatusCode::OK);
                let claim_ok_json: Value = serde_json::from_slice(
                    &axum::body::to_bytes(claim_ok.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                assert_eq!(claim_ok_json["state"].as_str(), Some("completed"));

                let deep_fail = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.run.deep_dive",
                    &json!({ "target_url": "https://app.example.com/" }),
                )
                .await;
                assert_eq!(deep_fail.status(), axum::http::StatusCode::OK);
                let deep_fail_json: Value = serde_json::from_slice(
                    &axum::body::to_bytes(deep_fail.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                assert_eq!(deep_fail_json["state"].as_str(), Some("failed"), "{deep_fail_json}");
                assert_eq!(
                    deep_fail_json["error"]["code"].as_str(),
                    Some("run.dispatch.planner_required"),
                    "{deep_fail_json}"
                );

                Ok(())
            })
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_once(
        "src_proxy_bridge_strict_scope_and_header_strip",
        || {
            let dir = reset_case_dir(&prop_root.path().join("src_proxy_bridge"))?;
            let state_dir = dir
                .canonicalize()
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let store = Store::open(state_dir.join("muteki.sqlite"))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(state_dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = std::sync::Arc::new(muteki_server::AppState::new(store));
            state
                .business
                .mark_ready(muteki_server::business::Module::Chat);
            state
                .business
                .mark_ready(muteki_server::business::Module::Src);
            rt.block_on(async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let target_port = target_listener.local_addr().unwrap().port();
                let seen_headers = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
                let seen_clone = seen_headers.clone();
                let server_task = tokio::spawn(async move {
                    if let Ok((mut sock, _)) = target_listener.accept().await {
                        let mut buf = [0u8; 4096];
                        if let Ok(n) = sock.read(&mut buf).await {
                            *seen_clone.lock().unwrap() =
                                String::from_utf8_lossy(&buf[..n]).into_owned();
                            let _ = sock
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                                .await;
                        }
                    }
                });

                let target_url = format!("http://127.0.0.1:{target_port}/");
                let created_resp = src_api::create_task(
                    axum::extract::State(state.clone()),
                    axum::Json(json!({
                        "title": "Proxy Bridge Strict Scope",
                        "goal": "Verify strict scope and header stripping",
                        "authorization": { "targets": [target_url] },
                        "idempotency_key": "prop-proxy-bridge-1"
                    })),
                )
                .await;
                let created: Value = serde_json::from_slice(
                    &axum::body::to_bytes(created_resp.into_body(), 1024 * 1024)
                        .await
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let task_id = created["output"]["task_id"]
                    .as_str()
                    .ok_or_else(|| TestCaseError::fail("missing task_id"))?;

                let import_resp = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.identity.session.import",
                    &json!({
                        "context_id": "user_a",
                        "domain": "127.0.0.1",
                        "cookie_string": "sid=alice_token"
                    }),
                )
                .await;
                assert_eq!(import_resp.status(), axum::http::StatusCode::OK);

                let proxy = src_api::ensure_task_execution_proxy(state.clone(), task_id, false)
                    .await
                    .map_err(TestCaseError::fail)?;
                let proxy_port = proxy["port"].as_u64().unwrap() as u16;
                let proxy_user = proxy["proxy_username"].as_str().unwrap_or("");
                let proxy_pass = proxy["proxy_password"].as_str().unwrap_or("");
                use base64::Engine;
                let auth_b64 = base64::engine::general_purpose::STANDARD
                    .encode(format!("{proxy_user}:{proxy_pass}"));

                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let in_scope_req = format!(
                    "GET http://127.0.0.1:{target_port}/echo HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\nProxy-Authorization: Basic {auth_b64}\r\nX-Muteki-Identity: user_a\r\nX-Muteki-Strict-Scope: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream
                    .write_all(in_scope_req.as_bytes())
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let mut resp1 = Vec::new();
                let _ = stream.read_to_end(&mut resp1).await;
                let resp1_str = String::from_utf8_lossy(&resp1);
                assert!(resp1_str.starts_with("HTTP/1.1 200"));
                let _ = server_task.await;
                let captured = seen_headers.lock().unwrap().to_ascii_lowercase();
                assert!(!captured.contains("x-muteki-identity"));
                assert!(!captured.contains("x-muteki-strict-scope"));
                assert!(captured.contains("cookie: sid=alice_token"));

                let mut blocked_stream = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let out_scope_req = format!(
                    "GET http://evil.example.invalid/secret HTTP/1.1\r\nHost: evil.example.invalid\r\nProxy-Authorization: Basic {auth_b64}\r\nX-Muteki-Strict-Scope: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                blocked_stream
                    .write_all(out_scope_req.as_bytes())
                    .await
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let mut resp2 = Vec::new();
                let _ = blocked_stream.read_to_end(&mut resp2).await;
                let resp2_str = String::from_utf8_lossy(&resp2);
                assert!(resp2_str.contains("403 Forbidden"));
                assert!(resp2_str.contains("X-Muteki-Blocked: out_of_scope"));

                let _ = src_api::command_view(
                    state.clone(),
                    task_id,
                    "src.proxy_bridge.stop",
                    &json!({}),
                )
                .await;
                Ok(())
            })
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "streaming_turn_compaction_lossless_and_zero_gap",
        (
            1usize..=6,
            1usize..=4,
            proptest::collection::vec(0u8..8, 12..140),
        ),
        |(agent_count, turns, event_kinds)| {
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let tid = "thread-prop-compact";
            let mut stream_seq = 1u64;
            for turn_idx in 0..turns {
                let turn_id = format!("turn-{turn_idx}");
                let mut pending = Vec::new();
                pending.push(json!({
                    "event_id": format!("ev-{stream_seq}"),
                    "stream_seq": stream_seq,
                    "event_type": "core.turn.started",
                    "payload": {"thread_id": tid, "turn_id": turn_id}
                }));
                stream_seq += 1;
                for (step, kind) in event_kinds.iter().enumerate() {
                    let ev = match kind {
                        0 => json!({
                            "event_id": format!("ev-{stream_seq}"),
                            "stream_seq": stream_seq,
                            "event_type": "core.message.delta",
                            "payload": {"thread_id": tid, "turn_id": turn_id, "message_id": "m1", "text": "tok "}
                        }),
                        1 => json!({
                            "event_id": format!("ev-{stream_seq}"),
                            "stream_seq": stream_seq,
                            "event_type": "core.tool.progress",
                            "payload": {"thread_id": tid, "turn_id": turn_id, "tool_call_id": "call-1", "chunk": "c"}
                        }),
                        2 => json!({
                            "event_id": format!("ev-{stream_seq}"),
                            "stream_seq": stream_seq,
                            "event_type": "core.tool.progress",
                            "payload": {"thread_id": tid, "turn_id": turn_id, "tool_call_id": "call-1", "chunk": "res", "resources": [{"kind": "file", "path": "a.txt"}]}
                        }),
                        3 => json!({
                            "event_id": format!("ev-{stream_seq}"),
                            "stream_seq": stream_seq,
                            "event_type": "core.reasoning.summary",
                            "payload": {"thread_id": tid, "turn_id": turn_id, "item_id": "r1", "partial": true, "text": "think"}
                        }),
                        4 => json!({
                            "event_id": format!("ev-{stream_seq}"),
                            "stream_seq": stream_seq,
                            "event_type": "core.reasoning.summary",
                            "payload": {"thread_id": tid, "turn_id": turn_id, "item_id": "r1", "partial": false, "text": format!("summary-{step}")}
                        }),
                        5 => json!({
                            "event_id": format!("ev-{stream_seq}"),
                            "stream_seq": stream_seq,
                            "event_type": "core.agent.event",
                            "payload": {"thread_id": tid, "turn_id": turn_id, "event": {"type": "item_updated", "id": "item-1", "text": format!("u-{step}")}}
                        }),
                        6 => {
                            let aid = format!("agent-{}", step % agent_count);
                            json!({
                                "event_id": format!("ev-{stream_seq}"),
                                "stream_seq": stream_seq,
                                "event_type": "core.agent.updated",
                                "payload": {"thread_id": tid, "turn_id": turn_id, "patch": true, "agents": [{"agent_id": aid, "activity": format!("act-{step}")}]}
                            })
                        }
                        _ => json!({
                            "event_id": format!("ev-{stream_seq}"),
                            "stream_seq": stream_seq,
                            "event_type": "core.agent.event",
                            "payload": {"thread_id": tid, "turn_id": turn_id, "event": {"type": "delta", "item_id": "item-1", "text": "x".repeat(600)}}
                        }),
                    };
                    pending.push(ev);
                    stream_seq += 1;
                }
                pending.push(json!({
                    "event_id": format!("ev-{stream_seq}"),
                    "stream_seq": stream_seq,
                    "event_type": "core.tool.completed",
                    "payload": {"thread_id": tid, "turn_id": turn_id, "tool_call_id": "call-1", "output": "done"}
                }));
                stream_seq += 1;
                pending.push(json!({
                    "event_id": format!("ev-{stream_seq}"),
                    "stream_seq": stream_seq,
                    "event_type": "core.message.completed",
                    "payload": {"thread_id": tid, "turn_id": turn_id, "message_id": "m1", "text": "final"}
                }));
                stream_seq += 1;
                pending.push(json!({
                    "event_id": format!("ev-{stream_seq}"),
                    "stream_seq": stream_seq,
                    "event_type": "core.turn.completed",
                    "payload": {"thread_id": tid, "turn_id": turn_id}
                }));
                stream_seq += 1;

                let doc = json!({
                    "thread": {"thread_id": tid, "title": "prop"},
                    "_pending_events": pending,
                });
                store
                    .chat_commit(tid, &doc)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
            }

            for turn_idx in 0..turns {
                let turn_id = format!("turn-{turn_idx}");
                store
                    .compact_turn_events(tid, &turn_id)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let second = store
                    .compact_turn_events(tid, &turn_id)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(second, 0);
            }
            let ops = store
                .operations_metrics("ep-prop")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(ops["stream_gap_count"].as_i64(), Some(0));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "seal_src_artifact_zero_clone_property",
        (
            prop_oneof![
                Just("conversation_threads".to_owned()),
                Just("runs".to_owned()),
                Just("src_artifacts".to_owned()),
            ],
            any::<bool>(),
            proptest::collection::vec(any::<u8>(), 0..256),
        ),
        |(collection, pre_sealed, raw_bytes)| {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);
            let mut doc = json!({"data": b64});
            if pre_sealed {
                doc["sha256"] = json!("preset-sha");
            }
            let sealed = store::seal_src_artifact(&collection, &doc)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            if collection == "src_artifacts" && !pre_sealed {
                prop_assert!(matches!(sealed, std::borrow::Cow::Owned(_)));
                let expected = format!("{:x}", Sha256::digest(&raw_bytes));
                prop_assert_eq!(sealed["sha256"].as_str(), Some(expected.as_str()));
                prop_assert_eq!(sealed["integrity_version"].as_i64(), Some(1));
            } else {
                prop_assert!(matches!(sealed, std::borrow::Cow::Borrowed(_)));
                prop_assert!(std::ptr::eq(sealed.as_ref(), &doc));
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "activity_hub_and_receipt_cache_byte_budgets",
        (
            proptest::collection::vec((0usize..20, 0usize..6, 2usize..=4), 24..40),
            proptest::collection::vec((0usize..120, 1usize..=128), 32..96),
        ),
        |(shots, receipts)| {
            let hub = activity::Hub::default();
            for (idx, (tid_n, key_n, mib)) in shots.into_iter().enumerate() {
                let mut png = Vec::with_capacity(mib * 1024 * 1024);
                png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
                png.resize(mib * 1024 * 1024, (idx & 0xff) as u8);
                let ok = hub.record_picture(
                    &format!("t-{tid_n}"),
                    "turn-1",
                    &format!("browser:{key_n}"),
                    "browser",
                    png,
                );
                prop_assert!(ok);
                prop_assert!(hub.total_bytes() <= activity::MAX_TOTAL_BYTES);
            }

            let mut cache = ControlReceiptCache::default();
            for (idx, (k_idx, kib)) in receipts.into_iter().enumerate() {
                let payload = json!({
                    "seq": idx,
                    "blob": "R".repeat(kib * 1024),
                });
                cache.insert(format!("rcpt-{k_idx}"), payload);
                prop_assert!(cache.len() <= ControlReceiptCache::MAX_ENTRIES);
                prop_assert!(cache.total_bytes() <= ControlReceiptCache::MAX_TOTAL_BYTES);
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "run_registry_idle_handle_eviction",
        (26usize..=44, 1usize..=4),
        |(total_runs, active_subscribers)| {
            let dir = reset_case_dir(&prop_root.path().join("run_registry_eviction"))?;
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(&dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = muteki_server::AppState::new(store);
            let mut active_rxs = Vec::new();
            for i in 0..total_runs {
                let run_id = format!("run-{i}");
                state
                    .store
                    .put("runs", &run_id, &json!({"run_id": run_id, "running": false, "status": "finished"}))
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let h = state.runs.handle(&state, &run_id);
                if i < active_subscribers {
                    active_rxs.push(h.bus.subscribe());
                }
                drop(h);
            }
            state
                .runs
                .evict_idle_handles(runs::MAX_IDLE_RUN_HANDLES, 0);
            let count = state.runs.handle_count();
            prop_assert!(count <= runs::MAX_IDLE_RUN_HANDLES + active_subscribers);
            prop_assert!(count >= active_subscribers);
            let reloaded = state.runs.handle(&state, "run-0");
            prop_assert!(reloaded.bus.receiver_count() >= 1);
            drop(active_rxs);
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let queue_field_strategy = || {
        prop_oneof![
            Just(None),
            Just(Some(Value::Null)),
            Just(Some(json!("corrupt"))),
            Just(Some(json!(123))),
            Just(Some(json!([{"name": "a.png"}]))),
        ]
    };
    let res = run_prop(
        "conversation_view_queue_arrays_normalized",
        proptest::collection::vec((queue_field_strategy(), queue_field_strategy()), 0..=6),
        |specs| {
            let items: Vec<Value> = specs
                .iter()
                .enumerate()
                .map(|(idx, (attachments, capability_refs))| {
                    let mut row = json!({
                        "queue_id": format!("q-{idx}"),
                        "thread_id": "t-prop",
                        "origin": "user",
                        "text": format!("msg-{idx}"),
                        "status": "queued",
                    });
                    if let Some(obj) = row.as_object_mut() {
                        if let Some(att) = attachments {
                            obj.insert("attachments".into(), att.clone());
                        }
                        if let Some(caps) = capability_refs {
                            obj.insert("capability_refs".into(), caps.clone());
                        }
                    }
                    row
                })
                .collect();
            let doc = json!({
                "thread": { "thread_id": "t-prop", "state": {} },
                "runtime": {},
                "messages": [],
                "turns": [],
                "artifacts": [],
                "tools": [],
                "queue": items,
            });
            for projected in [
                conversation_view::timeline(&doc, 50),
                conversation_view::snapshot(&doc),
            ] {
                let queue = projected["queue"]
                    .as_array()
                    .ok_or_else(|| TestCaseError::fail("queue must be an array"))?;
                prop_assert_eq!(queue.len(), specs.len());
                for (row, (attachments, capability_refs)) in queue.iter().zip(specs.iter()) {
                    prop_assert!(row["attachments"].is_array());
                    prop_assert!(row["capability_refs"].is_array());
                    match attachments {
                        Some(v) if v.is_array() => prop_assert_eq!(&row["attachments"], v),
                        _ => prop_assert_eq!(&row["attachments"], &json!([])),
                    }
                    match capability_refs {
                        Some(v) if v.is_array() => prop_assert_eq!(&row["capability_refs"], v),
                        _ => prop_assert_eq!(&row["capability_refs"], &json!([])),
                    }
                }
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "pricing_tier_and_variant_resolution_invariants",
        (
            1u64..500u64,
            1u64..500u64,
            1u64..500u64,
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
        |(base_in, fast_in, flex_in, long_ctx, fast_mode, has_prompt_override)| {
            let store = Store::open(":memory:").map_err(|e| TestCaseError::fail(e.to_string()))?;
            let std_in_tok = (base_in as f64) * 1e-6;
            let std_out_tok = (base_in as f64) * 4e-6;
            let fast_in_tok = (fast_in as f64) * 1e-6;
            let fast_out_tok = (fast_in as f64) * 4e-6;
            let flex_in_tok = (flex_in as f64) * 1e-6;
            let flex_out_tok = (flex_in as f64) * 4e-6;
            let long_std_tok = std_in_tok * 2.0;
            let long_fast_tok = fast_in_tok * 2.0;
            store
                .put(
                    "pricing_live_cache",
                    "public_model_prices",
                    &json!({
                        "document": {
                            "_meta": { "schema_version": 1, "generated_at": "2026-12-04T00:00:00Z" },
                            "gpt-6.2-sol": {
                                "input_cost_per_token": std_in_tok,
                                "output_cost_per_token": std_out_tok,
                                "input_cost_per_token_priority": fast_in_tok,
                                "output_cost_per_token_priority": fast_out_tok,
                                "input_cost_per_token_flex": flex_in_tok,
                                "output_cost_per_token_flex": flex_out_tok
                            },
                            "cursor/grok-4.7": {
                                "input_cost_per_token": std_in_tok,
                                "output_cost_per_token": std_out_tok,
                                "_cursor_pricing": {
                                    "variant": "standard",
                                    "fast_model_id": "grok-4.7-fast",
                                    "long_context_threshold_input_tokens": 256000,
                                    "long_context_model_id": "grok-4.7-long"
                                }
                            },
                            "cursor/grok-4.7-fast": {
                                "input_cost_per_token": fast_in_tok,
                                "output_cost_per_token": fast_out_tok,
                                "_cursor_pricing": {
                                    "variant": "fast",
                                    "long_context_threshold_input_tokens": 256000,
                                    "long_context_model_id": "grok-4.7-fast-long"
                                }
                            },
                            "cursor/grok-4.7-long": {
                                "input_cost_per_token": long_std_tok,
                                "output_cost_per_token": std_out_tok * 2.0,
                                "_cursor_pricing": {
                                    "variant": "500k",
                                    "fast_model_id": "grok-4.7-fast-long",
                                    "long_context_threshold_input_tokens": 256000,
                                    "long_context_model_id": "grok-4.7-long",
                                    "short_context_model_id": "grok-4.7"
                                }
                            },
                            "cursor/grok-4.7-fast-long": {
                                "input_cost_per_token": long_fast_tok,
                                "output_cost_per_token": fast_out_tok * 2.0,
                                "_cursor_pricing": {
                                    "variant": "500k fast",
                                    "long_context_threshold_input_tokens": 256000,
                                    "long_context_model_id": "grok-4.7-fast-long",
                                    "short_context_model_id": "grok-4.7-fast"
                                }
                            },
                            "gemini/gemini-4-neon": {
                                "input_cost_per_token": std_in_tok,
                                "output_cost_per_token": std_out_tok
                            },
                            "claude-fable-5-1": {
                                "input_cost_per_token": std_in_tok,
                                "output_cost_per_token": std_out_tok,
                                "provider_specific_entry": {"fast": 2}
                            },
                            "zai/glm-5.3": {
                                "input_cost_per_token": flex_in_tok,
                                "output_cost_per_token": flex_out_tok
                            }
                        },
                        "fetched_at": 1_800_000_000.0
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let ctx = if long_ctx { "500k" } else { "256k" };
            let fast = if fast_mode { "true" } else { "false" };
            let mut cursor_req = json!({
                "engine": "cursor",
                "model": format!("grok-4.7[context={ctx},reasoning_effort=low,fast={fast}]")
            });
            if has_prompt_override {
                cursor_req["input_tokens"] = json!(100000);
            }
            let resolved = muteki_server::pricing_read::resolve(
                &store,
                &[
                    json!({"engine": "codex", "model": "gpt-6.2-sol", "speed": "priority"}),
                    json!({"engine": "codex", "model": "gpt-6.2-sol", "speed": "fast"}),
                    json!({"engine": "codex", "model": "gpt-6.2-sol", "speed": "flex"}),
                    cursor_req,
                    json!({"engine": "agy", "model": "gemini-4-neon"}),
                    json!({"engine": "droid", "model": "claude-fable-5.1-fast"}),
                    json!({"engine": "droid", "model": "glm-5.3"}),
                ],
            )
            .map_err(TestCaseError::fail)?;
            let items = resolved["items"]
                .as_array()
                .ok_or_else(|| TestCaseError::fail("items must be array"))?;
            prop_assert_eq!(items[0]["status"].as_str(), Some("catalog"));
            prop_assert_eq!(&items[0]["rates"], &items[1]["rates"]);
            prop_assert_eq!(items[2]["status"].as_str(), Some("catalog"));
            prop_assert!((items[2]["rates"]["input"].as_f64().unwrap() - (flex_in as f64)).abs() < 1e-9);
            prop_assert_eq!(items[3]["status"].as_str(), Some("catalog"));
            let expect_long = !has_prompt_override && long_ctx;
            let expected_cursor_in = match (fast_mode, expect_long) {
                (false, false) => base_in as f64,
                (false, true) => (base_in as f64) * 2.0,
                (true, false) => fast_in as f64,
                (true, true) => (fast_in as f64) * 2.0,
            };
            prop_assert!((items[3]["rates"]["input"].as_f64().unwrap() - expected_cursor_in).abs() < 1e-9);
            prop_assert_eq!(items[4]["status"].as_str(), Some("catalog"));
            prop_assert_eq!(items[5]["status"].as_str(), Some("catalog"));
            prop_assert!((items[5]["rates"]["input"].as_f64().unwrap() - (base_in as f64) * 2.0).abs() < 1e-9);
            prop_assert_eq!(items[6]["status"].as_str(), Some("catalog"));
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_once(
        "server_executable_never_self_spawns_non_server_binary",
        || {
            let expected = if cfg!(windows) {
                "muteki-server.exe"
            } else {
                "muteki-server"
            };
            if let Ok(resolved) = muteki_server::runtime_guardian::server_executable() {
                prop_assert_eq!(
                    resolved.file_name().and_then(|name| name.to_str()),
                    Some(expected)
                );
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "store_state_dir_falls_back_to_db_parent_not_cwd_dot_state",
        "[a-z0-9]{2,8}",
        |tag| {
            let dir = reset_case_dir(&prop_root.path().join("state_dir_fallback"))?;
            let nested = dir.join("db-slot");
            std::fs::create_dir_all(&nested).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let store = Store::open(nested.join("muteki.sqlite"))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "probe_tag", &json!(tag))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = muteki_server::AppState::new(store);
            prop_assert_eq!(native_chat::state_dir(&state), nested);
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    let res = run_prop(
        "src_inspection_sync_is_read_only_and_idempotent_no_chmod_churn",
        (
            prop_oneof![Just("alpha"), Just("beta"), Just("gamma")],
            "[a-z0-9]{3,10}",
        ),
        |(task_tag, thread_tag)| {
            let dir = reset_case_dir(&prop_root.path().join("src_inspection_readonly"))?;
            let store = Store::open(":memory:")
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            store
                .put("system", "state_dir", &json!(&dir))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let task_id = format!("src_prop_{task_tag}");
            store
                .put(
                    "src_tasks",
                    &task_id,
                    &json!({
                        "task_id": task_id,
                        "title": format!("Readonly Sync Check {thread_tag}"),
                        "lifecycle": {"state": "active"},
                        "binding": {"task_id": task_id, "thread_id": format!("thr_{thread_tag}")}
                    }),
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let state = muteki_server::AppState::new(store);
            let pending = src_api::sync_inspection_for_task(&state, &task_id)
                .map_err(TestCaseError::fail)?;
            prop_assert!(pending.is_empty());
            prop_assert!(!dir.join("src-worker-egress").exists());
            prop_assert!(!dir.join("src-browser").exists());

            let worker_hash = format!("{:x}", Sha256::digest(format!("{task_id}:worker").as_bytes()));
            let browser_hash = format!("{:x}", Sha256::digest(task_id.as_bytes()));
            let worker_dir = dir
                .join("src-worker-egress")
                .join(format!("muteki-src-egress-{}", &worker_hash[..24]));
            let browser_dir = dir.join("src-browser").join(&browser_hash[..24]);
            muteki_server::private_files::ensure_dir_mode(&worker_dir, 0o2770)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            muteki_server::private_files::ensure_dir_mode(&browser_dir, 0o700)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let before_worker = std::fs::symlink_metadata(&worker_dir)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let before_browser = std::fs::symlink_metadata(&browser_dir)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let before_worker_ctime = (before_worker.ctime(), before_worker.ctime_nsec());
                let before_browser_ctime = (before_browser.ctime(), before_browser.ctime_nsec());

                muteki_server::private_files::ensure_dir_mode(&worker_dir, 0o2770)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                muteki_server::private_files::ensure_dir_mode(&browser_dir, 0o700)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let pending_again = src_api::sync_inspection_for_task(&state, &task_id)
                    .map_err(TestCaseError::fail)?;
                prop_assert!(pending_again.is_empty());

                let after_worker = std::fs::symlink_metadata(&worker_dir)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let after_browser = std::fs::symlink_metadata(&browser_dir)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(
                    (after_worker.ctime(), after_worker.ctime_nsec()),
                    before_worker_ctime
                );
                prop_assert_eq!(
                    (after_browser.ctime(), after_browser.ctime_nsec()),
                    before_browser_ctime
                );
            }
            Ok(())
        },
    );
    if let Err(e) = res {
        errors.push(e);
    }

    if errors.is_empty() {
        println!("ALL RUST PROPERTY SUITES PASSED");
        ExitCode::SUCCESS
    } else {
        for err in errors {
            eprintln!("{err}");
        }
        ExitCode::FAILURE
    }
}
