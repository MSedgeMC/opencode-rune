//! Behavioral parity tests comparing opencode-rune's pure-logic modules
//! against opencode-client-core (client-core-rs).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use opencode_client_core::protocol::model::{
    ModelInfo as CoreModelInfo, SessionInfo as CoreSessionInfo, SessionTime,
};
use opencode_client_core::protocol::sse::{SseEvent, SseFrameDecoder};
use opencode_client_core::search::fold as core_fold;
use opencode_client_core::search::fuzzy as core_fuzzy;
use opencode_client_core::search::ranking as core_ranking;
use opencode_client_core::server::{pairing as core_pairing, url as core_url};
use opencode_client_core::session::activity as core_activity;

use opencode_kit::model::SessionInfo as RuneSessionInfo;
use opencode_runtime::catalog::{Catalog, THRESHOLD};
use opencode_runtime::pairing as feat_pairing;
use opencode_search::{SearchFold, file_rank, fuzzysort, model_search};
use serde_json::json;

// ============================================================================
// Reference snapshot of origin/dev:crates/opencode-runtime/src/pairing.rs
// ============================================================================
mod origin_dev_pairing {
    use serde_json::Value;

    pub fn normalize(input: &str) -> Option<String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_owned()
        } else {
            format!("http://{trimmed}")
        };
        Some(with_scheme.trim_end_matches('/').to_owned())
    }

    struct Parsed {
        scheme: String,
        authority: String,
        host: String,
        port: Option<u16>,
        path: String,
        query: bool,
    }

    fn parse(value: &str) -> Option<Parsed> {
        if value.contains('#') || value.chars().any(char::is_whitespace) {
            return None;
        }
        let uri: http::Uri = value.parse().ok()?;
        let scheme = uri.scheme_str()?.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let authority = uri.authority()?;
        Some(Parsed {
            scheme,
            authority: authority.as_str().to_owned(),
            host: authority.host().to_ascii_lowercase(),
            port: authority.port_u16(),
            path: uri.path().to_owned(),
            query: uri.query().is_some(),
        })
    }

    pub fn server_address(value: &str) -> Option<String> {
        let trimmed = value.trim();
        if trimmed.contains("://")
            && !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        {
            return None;
        }
        let normalized = normalize(value)?;
        let url = parse(&normalized)?;
        if url.authority.contains('@') || url.query {
            return None;
        }
        Some(normalized)
    }

    pub fn bare_server_address(value: &str) -> Option<String> {
        let address = server_address(value)?;
        let url = parse(&address)?;
        if !(url.path.is_empty() || url.path == "/") {
            return None;
        }
        if url.host != "localhost"
            && !url.host.contains('.')
            && !url.host.starts_with('[')
            && url.port.is_none()
        {
            return None;
        }
        Some(address)
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Link {
        pub urls: Vec<String>,
        pub code: String,
        pub name: Option<String>,
    }

    fn valid_code(code: &str) -> bool {
        !code.is_empty()
            && code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }

    pub fn pairing_link(value: &str) -> Option<Link> {
        let trimmed = value.trim();
        if trimmed.starts_with('{') {
            let v: Value = serde_json::from_str(trimmed).ok()?;
            let code = v["code"].as_str()?;
            let list = v["urls"].as_array()?;
            if !valid_code(code) || list.iter().any(|u| !u.is_string()) {
                return None;
            }
            let mut seen: Vec<&str> = Vec::new();
            for u in list.iter().filter_map(Value::as_str) {
                if !seen.contains(&u) {
                    seen.push(u);
                }
            }
            let urls: Vec<String> = seen.iter().map(|u| server_address(u)).collect::<Option<_>>()?;
            if urls.is_empty() {
                return None;
            }
            let name = match v.get("name") {
                None => None,
                Some(name) => Some(name.as_str()?.to_owned()),
            };
            return Some(Link { urls, code: code.to_owned(), name });
        }
        let url = parse(trimmed)?;
        let code = url.path.strip_prefix("/auth/connect/").filter(|c| !c.contains('/'))?;
        let address = server_address(&format!("{}://{}", url.scheme, url.authority))?;
        valid_code(code).then(|| Link { urls: vec![address], code: code.to_owned(), name: None })
    }
}

// ============================================================================
// 1. Pairing & URL Normalization Parity
// ============================================================================
#[test]
fn parity_pairing_and_url_normalization() {
    // normalize: direct delegation and parity on canonical inputs
    for input in [
        "",
        "   ",
        "localhost",
        "localhost:4096",
        "  localhost:4096/// ",
        "http://localhost:4096/",
        "https://example.com/sub/",
        "[::1]:4096",
        "http://[::1]:4096/",
        "example.com/a/b/",
    ] {
        let old = origin_dev_pairing::normalize(input);
        let core = core_url::normalize_server_url(input);
        let feat = feat_pairing::normalize(input);
        assert_eq!(core, feat, "feat_pairing::normalize must delegate to core for {input:?}");
        assert_eq!(old, core, "normalize parity mismatch for {input:?}");
    }

    // bare_server_address("mybox.ts.net/") now matches origin/dev
    for input in [
        "",
        "localhost",
        "localhost:4096",
        "localhost:443",
        "mybox.ts.net",
        "mybox.ts.net/",
        "192.168.1.5:4096",
        "192.168.1.5",
        "[::1]",
        "[::1]:4096",
        "myhost:4096",
        "myhost",
        "pairing-code",
        "example.com/path",
        "https://example.com/path",
        "https://example.com/",
        "http://example.com///",
        "user@example.com",
        "example.com?x=1",
        "example.com#h",
        "ftp://example.com",
    ] {
        let old = origin_dev_pairing::bare_server_address(input);
        let core = core_url::bare_server_address(input);
        let feat = feat_pairing::bare_server_address(input);
        assert_eq!(core, feat, "feat_pairing::bare_server_address mismatch for {input:?}");
        assert_eq!(old, core, "bare_server_address parity mismatch for {input:?}");
    }
    assert_eq!(
        core_url::bare_server_address("mybox.ts.net/"),
        Some("http://mybox.ts.net".to_owned())
    );

    // pairing_link: canonical inputs match origin/dev and feat delegates cleanly
    for input in [
        "https://mybox.ts.net/auth/connect/code_42",
        "http://localhost:4096/auth/connect/abc-123",
        "http://localhost:4096/auth/connect/abc-123/",
        "http://localhost:4096/auth/connect/code_42#frag",
        "http://[::1]:4096/auth/connect/code_42",
        "http://user:pass@localhost:4096/auth/connect/code_42",
        "http://localhost:4096/auth/connect/a/b",
        "http://localhost:4096/auth/connect/",
        "http://localhost:4096/auth/connect/bad!code",
        r#"{"code":"abc-123","urls":["http://192.168.1.5:4096/"],"name":"Studio"}"#,
        r#"{"code":" abc-123 ","urls":["http://localhost:4096"]}"#,
        r#"{"code":"abc-123","urls":["http://localhost:4096","ftp://bad.example"]}"#,
        r#"{"code":"abc-123","urls":[]}"#,
        r#"{"code":"bad code!","urls":["http://localhost:4096"]}"#,
    ] {
        let old = origin_dev_pairing::pairing_link(input);
        let core = core_pairing::parse_pairing_link(input).ok().map(|p| origin_dev_pairing::Link {
            urls: p.urls,
            code: p.code,
            name: p.name,
        });
        let feat = feat_pairing::pairing_link(input).map(|p| origin_dev_pairing::Link {
            urls: p.urls,
            code: p.code,
            name: p.name,
        });
        assert_eq!(core, feat, "feat_pairing::pairing_link mismatch for {input:?}");
        assert_eq!(old, core, "pairing_link parity mismatch for {input:?}");
    }

    // Additional client-core pairing formats (deep links)
    let deep = feat_pairing::pairing_link(
        "opencode://pair?code=c1&url=http%3A%2F%2F192.168.1.5%3A4096&name=My%20Box",
    )
    .unwrap();
    assert_eq!(deep.code, "c1");
    assert_eq!(deep.urls, vec!["http://192.168.1.5:4096"]);
    assert_eq!(deep.name.as_deref(), Some("My Box"));

    // Literal '+' is preserved (not converted to space)
    let deep_plus = feat_pairing::pairing_link(
        "opencode://pair?code=c1&url=http%3A%2F%2F192.168.1.5%3A4096&name=My+Box",
    )
    .unwrap();
    assert_eq!(deep_plus.name.as_deref(), Some("My+Box"));

    // Disallowed credential query parameters are rejected
    assert!(
        feat_pairing::pairing_link(
            "opencode://pair?code=c1&url=http://localhost:4096&password=secret"
        )
        .is_none()
    );
}

// ============================================================================
// 2. SSE Framing & OpenCode V2 Envelope Parity
// ============================================================================
#[test]
fn parity_sse_v2_envelope_and_ignored_payload() {
    // OpenCode V2 "data" envelope is read directly for handled events
    let v2_status =
        br#"data: {"type":"session.status","data":{"session_id":"ses_1","status":"busy"}}"#;
    let mut frame = v2_status.to_vec();
    frame.extend_from_slice(b"\n\n");

    let mut decoder = SseFrameDecoder::new();
    let events = decoder.push_bytes(&frame).unwrap();
    assert_eq!(
        events,
        vec![SseEvent::SessionStatus {
            session_id: "ses_1".into(),
            status: "busy".into(),
            busy: true,
        }]
    );

    // OpenCode V2 "data" envelope takes precedence over legacy "properties" envelope
    let both_envelopes = concat!(
        r#"data: {"type":"session.status","data":{"session_id":"from_data","status":"busy"},"properties":{"session_id":"from_props","status":"idle"}}"#,
        "\n\n"
    );
    let mut decoder = SseFrameDecoder::new();
    assert_eq!(
        decoder.push_bytes(both_envelopes.as_bytes()).unwrap(),
        vec![SseEvent::SessionStatus {
            session_id: "from_data".into(),
            status: "busy".into(),
            busy: true,
        }]
    );

    // Legacy "properties" envelope still works as fallback when "data" is absent
    let props_delta = concat!(
        r#"data: {"type":"text.delta","properties":{"session_id":"s1","message_id":"m1","part_id":"p1","delta":"hi"}}"#,
        "\n\n"
    );
    let mut decoder = SseFrameDecoder::new();
    assert_eq!(
        decoder.push_bytes(props_delta.as_bytes()).unwrap(),
        vec![SseEvent::TextDelta {
            session_id: "s1".into(),
            message_id: "m1".into(),
            part_id: "p1".into(),
            delta: "hi".into(),
            accumulated_text: None,
        }]
    );

    // Unhandled events return SseEvent::Ignored with the full raw JSON payload preserved
    let v2_created = concat!(
        r#"data: {"type":"session.created","id":"evt_1","created":1700000000,"location":"/tmp/w","data":{"id":"ses_1"}}"#,
        "\n\n"
    );
    let mut decoder = SseFrameDecoder::new();
    assert_eq!(
        decoder.push_bytes(v2_created.as_bytes()).unwrap(),
        vec![SseEvent::Ignored {
            event_type: "session.created".into(),
            data: json!({
                "type": "session.created",
                "id": "evt_1",
                "created": 1700000000,
                "location": "/tmp/w",
                "data": { "id": "ses_1" }
            }),
        }]
    );

    // Chunked vs 1-byte decoding invariance, handshake gate, and CRLF/LF support
    let stream = concat!(
        ": keepalive\r\n",
        r#"data: {"type":"server.connected"}"#,
        "\r\n\r\n",
        r#"data: {"type":"session.status","data":{"session_id":"s1","status":"idle"}}"#,
        "\n\n"
    )
    .as_bytes();
    let mut whole = SseFrameDecoder::new().with_require_connected_first(true);
    let whole_events = whole.push_bytes(stream).unwrap();

    let mut bytewise = SseFrameDecoder::new().with_require_connected_first(true);
    let mut bytewise_events = Vec::new();
    for &b in stream {
        bytewise_events.extend(bytewise.push_bytes(&[b]).unwrap());
    }
    assert_eq!(whole_events, bytewise_events);
    assert_eq!(
        whole_events,
        vec![
            SseEvent::Heartbeat,
            SseEvent::ServerConnected,
            SseEvent::SessionStatus {
                session_id: "s1".into(),
                status: "idle".into(),
                busy: false,
            },
        ]
    );

    // Handshake gate rejects non-connected first event
    let mut strict = SseFrameDecoder::new().with_require_connected_first(true);
    assert!(strict.push_bytes(&frame).is_err());

    // Frame limit enforcement
    let payload = br#"{"type":"server.connected"}"#;
    let connected_frame = concat!(r#"data: {"type":"server.connected"}"#, "\n\n").as_bytes();
    assert!(
        SseFrameDecoder::new()
            .with_max_frame_bytes(payload.len())
            .push_bytes(connected_frame)
            .is_err()
    );
    assert_eq!(
        SseFrameDecoder::new()
            .with_max_frame_bytes(payload.len() + 6)
            .push_bytes(connected_frame)
            .unwrap(),
        vec![SseEvent::ServerConnected]
    );
}

// ============================================================================
// 3. Search Parity (fold, fuzzy, model_search, file_rank)
// ============================================================================
#[test]
fn parity_search_fold_and_fuzzy() {
    for input in [
        "",
        "Hello, World! 123",
        "Café Résumé",
        "Cafe\u{0301}!",
        "naïve über Ångström",
        "ﬁle \u{0130}stanbul",
        "Ёлка ёжик",
        "\u{0301}\u{0308}",
    ] {
        let rune_folded = SearchFold::default().fold(input);
        let core_plain = core_fold::fold_plain(input);
        let core_mapped = core_fold::fold_with_map(input);
        assert_eq!(core_plain, core_mapped.text);
        assert_eq!(rune_folded, core_plain, "fold parity mismatch for {input:?}");
    }

    // Span mapping parity across precomposed, decomposed, and ligature inputs
    for (input, needle) in [
        ("Café Résumé", "cafe"),
        ("Café Résumé", "e"),
        ("Cafe\u{0301}!", "e"),
        ("ﬁle \u{0130}stanbul", "fi"),
        ("ﬁle \u{0130}stanbul", "istanbul"),
    ] {
        let rf = SearchFold::default().fold_with_map(input);
        let cf = core_fold::fold_with_map(input);
        let r_idx = rf.text().find(needle).unwrap();
        let c_idx = cf.text.find(needle).unwrap();
        assert_eq!(
            rf.source_range(r_idx..r_idx + needle.len()).map(|r| &input[r]),
            cf.map_range(c_idx, c_idx + needle.len()).map(|(s, e)| &input[s..e]),
            "span mapping mismatch for {input:?} / {needle:?}"
        );
    }

    // Fuzzy exact-order parity on representative queries
    let corpus = [
        "abc",
        "abcdef",
        "foo_abc",
        "xxabcxx",
        "axbxc",
        "Café Résumé",
        "crates/core/src/ranking.rs",
        "src/ranking.rs",
        "ranking.rs",
        "GPT-4.1",
        "GPT-4.1 Mini",
    ];
    let rune_targets: Vec<Vec<fuzzysort::Target>> =
        corpus.iter().map(|s| vec![fuzzysort::Target::new(s)]).collect();
    let rune_refs: Vec<&[fuzzysort::Target]> = rune_targets.iter().map(Vec::as_slice).collect();
    let core_targets: Vec<core_fuzzy::PreparedTarget> =
        corpus.iter().map(|s| core_fuzzy::PreparedTarget::new(*s)).collect();

    for q in ["abc", "ranking", "cafe", "café", "gpt41"] {
        let r_names: Vec<&str> = fuzzysort::go(q, &rune_refs).iter().map(|&i| corpus[i]).collect();
        let c_names: Vec<&str> = core_fuzzy::fuzzy_search(q, &core_targets, corpus.len())
            .into_iter()
            .map(|(i, _)| corpus[i])
            .collect();
        assert_eq!(r_names, c_names, "fuzzy_search parity mismatch for {q:?}");
    }
}

#[test]
fn parity_search_models() {
    let models = vec![
        CoreModelInfo {
            id: "gpt-4.1".into(),
            catalog_id: None,
            name: "GPT-4.1".into(),
            provider_id: "openai".into(),
            provider_title: Some("OpenAI".into()),
            canonical_provider: None,
            context_limit: None,
            output_limit: None,
            reasoning: false,
            hidden: false,
        },
        CoreModelInfo {
            id: "gpt-4.1-mini".into(),
            catalog_id: None,
            name: "GPT-4.1 Mini".into(),
            provider_id: "openai".into(),
            provider_title: Some("OpenAI".into()),
            canonical_provider: None,
            context_limit: None,
            output_limit: None,
            reasoning: false,
            hidden: false,
        },
        CoreModelInfo {
            id: "gpt-5.5".into(),
            catalog_id: None,
            name: "GPT-5.5".into(),
            provider_id: "openai".into(),
            provider_title: Some("OpenAI".into()),
            canonical_provider: None,
            context_limit: None,
            output_limit: None,
            reasoning: true,
            hidden: false,
        },
        CoreModelInfo {
            id: "claude-3-5-sonnet".into(),
            catalog_id: None,
            name: "Claude 3.5 Sonnet".into(),
            provider_id: "anthropic".into(),
            provider_title: Some("Anthropic".into()),
            canonical_provider: None,
            context_limit: None,
            output_limit: None,
            reasoning: false,
            hidden: false,
        },
        CoreModelInfo {
            id: "gemini-2.5-pro".into(),
            catalog_id: None,
            name: "Gemini 2.5 Pro".into(),
            provider_id: "google".into(),
            provider_title: Some("Google".into()),
            canonical_provider: None,
            context_limit: None,
            output_limit: None,
            reasoning: true,
            hidden: false,
        },
        CoreModelInfo {
            id: "local-c1".into(),
            catalog_id: None,
            name: "Café Pro".into(),
            provider_id: "local".into(),
            provider_title: Some("Local".into()),
            canonical_provider: None,
            context_limit: None,
            output_limit: None,
            reasoning: false,
            hidden: false,
        },
    ];

    let rank_both = |q: &str| -> (Vec<&str>, Vec<&str>) {
        let mut r_scored: Vec<(usize, i64)> = models
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                let prov = m.provider_title.as_deref().unwrap_or(&m.provider_id);
                model_search::score(q, &[&m.name, prov, &m.id]).map(|s| (i, s))
            })
            .collect();
        r_scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let c_scored = core_ranking::rank_models(q, &models, models.len());
        let r_ids = r_scored.iter().map(|(i, _)| models[*i].id.as_str()).collect();
        let c_ids = c_scored.iter().map(|(i, _)| models[*i].id.as_str()).collect();
        (r_ids, c_ids)
    };

    // Compact queries (gpt41, gpt5, claude35) and 3-char fuzzy queries (snt, gemni, cld)
    // match opencode-search identically.
    for (q, expected) in [
        ("gpt41", vec!["gpt-4.1", "gpt-4.1-mini"]),
        ("gpt5", vec!["gpt-5.5"]),
        ("claude35", vec!["claude-3-5-sonnet"]),
        ("snt", vec!["claude-3-5-sonnet"]),
        ("gemni", vec!["gemini-2.5-pro"]),
        ("cld", vec!["claude-3-5-sonnet"]),
        ("gpt 4.1", vec!["gpt-4.1", "gpt-4.1-mini"]),
        ("gpt 4 1", vec!["gpt-4.1", "gpt-4.1-mini"]),
        ("gpt 5", vec!["gpt-5.5"]),
        ("claude 3.5", vec!["claude-3-5-sonnet"]),
        ("sonnet", vec!["claude-3-5-sonnet"]),
        ("anthropic", vec!["claude-3-5-sonnet"]),
        ("café", vec!["local-c1"]),
    ] {
        let (r_ids, c_ids) = rank_both(q);
        assert_eq!(r_ids, expected, "opencode-search result mismatch for {q:?}");
        assert_eq!(c_ids, expected, "client-core rank_models parity mismatch for {q:?}");
    }

    // Empty query preserves catalog order in both implementations
    let (r_empty, c_empty) = rank_both("");
    assert_eq!(r_empty, c_empty);
}

#[test]
fn parity_search_file_rank() {
    let paths: Vec<String> = [
        "ranking/deep/nested/other.rs",
        "crates/core/src/search/ranking.rs",
        "ranking.rs",
        "src/ranking_extra.rs",
        "docs/café.md",
        "skill://opencode/docs/intro.md",
        "C:\\work\\alpha\\main.rs",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    for q in ["", "ranking", "ranking.rs", "src/ranking", "café", "intro.md", "main.rs"] {
        let r_ranked = file_rank::rank_file_query(&paths, q);
        let c_ranked: Vec<String> = core_ranking::rank_workspace_paths(q, &paths, paths.len())
            .into_iter()
            .map(|(i, _)| paths[i].clone())
            .collect();
        assert_eq!(r_ranked, c_ranked, "file ranking parity mismatch for {q:?}");
    }
}

// ============================================================================
// 4. Session Family Cost Rollup Parity
// ============================================================================
#[test]
fn parity_session_family_cost_rollup() {
    let make_rune = |id: &str, parent: Option<&str>, cost: f64| RuneSessionInfo {
        id: id.to_owned(),
        parent: parent.map(str::to_owned),
        cost,
        ..RuneSessionInfo::default()
    };
    let make_core = |id: &str, parent: Option<&str>, cost: Option<f64>| CoreSessionInfo {
        id: id.to_owned(),
        parent_id: parent.map(str::to_owned),
        title: None,
        directory: None,
        project_id: None,
        first_prompt: None,
        time: SessionTime::default(),
        revert: None,
        cost_usd: cost,
        archived: false,
    };

    let mut r_vec = vec![
        make_rune("root", None, 1.25),
        make_rune("c1", Some("root"), 0.50),
        make_rune("c2", Some("root"), 0.25),
        make_rune("gc1", Some("c1"), 0.75),
        make_rune("other", None, 10.0),
        make_rune("other_c", Some("other"), 5.0),
    ];
    let mut c_vec = vec![
        make_core("root", None, Some(1.25)),
        make_core("c1", Some("root"), Some(0.50)),
        make_core("c2", Some("root"), Some(0.25)),
        make_core("gc1", Some("c1"), Some(0.75)),
        make_core("other", None, Some(10.0)),
        make_core("other_c", Some("other"), Some(5.0)),
    ];
    for k in 0..THRESHOLD {
        let id = format!("pad_{k}");
        r_vec.push(make_rune(&id, None, 0.0));
        c_vec.push(make_core(&id, None, Some(0.0)));
    }

    let tracked = rune::Tracked::new(r_vec);
    let cat = Catalog::default();

    // Root and leaf family totals match identically
    let r_root = cat.lookup(&tracked, "root").unwrap().1;
    let c_root = core_activity::family_cost_usd("root", &c_vec);
    assert!((r_root - 2.75).abs() < 1e-12);
    assert!((c_root - 2.75).abs() < 1e-12);

    let r_leaf = cat.lookup(&tracked, "gc1").unwrap().1;
    let c_leaf = core_activity::family_cost_usd("gc1", &c_vec);
    assert!((r_leaf - 0.75).abs() < 1e-12);
    assert!((c_leaf - 0.75).abs() < 1e-12);
}
