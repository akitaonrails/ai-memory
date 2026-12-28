use super::*;
use serde_json::json;

#[test]
fn bounded_body_schema_refuses_authority_depth_and_size_with_control() {
    let control = json!({"session_id":"sessão-界", "cwd":"/work", "_ai_memory_capture":{"actor":"untrusted provenance"}});
    check_body(&control).unwrap();
    assert!(check_body(&json!([control.clone()])).is_err());
    for field in ["workspace", "project", "actor", "author_id", "headers"] {
        let mut attack = control.clone();
        attack[field] = json!("forged");
        assert!(
            check_body(&attack).is_err(),
            "body authority must be refused"
        );
    }
    let mut deep = control.clone();
    for _ in 0..65 {
        deep = json!({"nested": deep});
    }
    assert!(check_body(&deep).is_err(), "deep bodies must be refused");
    let large = json!({"first":"x".repeat(140_000),"second":"x".repeat(140_000)});
    assert!(
        check_body(&large).is_err(),
        "body byte cap must be enforced"
    );
    let mut large_text = json!("x".repeat(256 * 1024 + 1));
    assert!(sanitize_external_value(&mut large_text).is_err());
    check_body(&control).unwrap();
}

#[test]
fn complete_literal_redaction_markers_survive_repeated_scrubbing() {
    for marker in [
        "[REDACTED]",
        "[REDACTED CREDENTIAL]",
        "[REDACTED PRIVATE KEY]",
    ] {
        let control = format!("界 token={marker} literal {marker}");
        assert_eq!(sanitize_external_text(&control), control);
        assert_eq!(
            sanitize_external_text(&sanitize_external_text(&control)),
            control
        );
    }
}

#[test]
fn secrets_are_rejected_in_all_envelope_positions_without_exposing_them() {
    for secret in [
        "Bearer abcdefghijklmnop",
        "github_pat_1234567890abcdefghijklmnop",
        "password=abcdefghi",
        "unsafe\u{1b}text",
    ] {
        assert_ne!(sanitize_external_text(secret), secret);
        for envelope in [
            json!(secret),
            json!({"session_id": secret}),
            json!({"cwd": secret}),
            json!({"source": secret}),
            json!({"metadata": [secret]}),
        ] {
            let error = reject_sensitive(&envelope).unwrap_err();
            assert!(!error.to_string().contains(secret));
        }
    }
    assert!(reject_sensitive(&json!({"nested": {"api_key": "short"}})).is_err());
    assert!(
        reject_sensitive(
            &json!({"session_id": "native", "cwd": "/work", "prompt": "ordinary text"})
        )
        .is_ok()
    );
}

#[test]
fn redacted_nested_values_validate_idempotently() {
    let body = json!({"session_id": "native", "cwd": "/work", "nested": {"token": "[REDACTED]", "api-key": "[REDACTED]"}});
    reject_sensitive(&body).unwrap();
    check_body(&body).unwrap();
    let mut again = body.clone();
    sanitize_external_value(&mut again).unwrap();
    assert_eq!(again, body);
}

#[test]
fn sanitation_keeps_native_identity_and_refuses_body_authority() {
    let mut body = json!({"session_id":"native", "cwd":"/work", "output":"\u{1b}[32m token=getToken() Bearer abcdefghijklmnop", "nested":{"password":"process.env.X"}});
    sanitize_external_value(&mut body).unwrap();
    assert_eq!(body["session_id"], "native");
    assert_eq!(body["cwd"], "/work");
    assert_eq!(body["nested"]["password"], "[REDACTED]");
    assert!(!body["output"].as_str().unwrap().contains(['\u{1b}']));
    check_body(&body).unwrap();
    for field in ["workspace", "project", "actor", "author_id", "headers"] {
        let mut forged = body.clone();
        forged[field] = "foreign".into();
        assert!(check_body(&forged).is_err());
    }
}

#[test]
fn sensitive_key_forms_redact_opaque_values_and_preserve_numeric_metrics() {
    let keys = [
        "accessToken",
        "refreshToken",
        "clientSecret",
        "privateKey",
        "x-api-key",
        "OPENAI_API_KEY",
        "accessKey",
        "HTTPAuthorization",
        "cookie",
        "sessionCookies",
        "credential",
        "credentials",
        "password",
        "token_count",
        "token_usage",
        "max_tokens",
        "input_tokens",
    ];
    for key in keys {
        let raw = json!({"nested": [{key: "fixture-value"}]});
        assert_eq!(sanitize_external_text("fixture-value"), "fixture-value");
        assert!(reject_sensitive(&raw).is_err());
        let mut safe = raw;
        sanitize_external_value(&mut safe).unwrap();
        assert_eq!(safe["nested"][0][key], "[REDACTED]");
        reject_sensitive(&safe).unwrap();
        let once = safe.clone();
        sanitize_external_value(&mut safe).unwrap();
        assert_eq!(safe, once);
    }
    let metrics = json!({"max_tokens": 12, "input_tokens": 123456789012345_u64, "token_count": 0, "token_usage": 1.25});
    let mut safe = metrics.clone();
    sanitize_external_value(&mut safe).unwrap();
    assert_eq!(safe, metrics);
    assert_eq!(
        serde_json::to_string(&safe).unwrap(),
        serde_json::to_string(&metrics).unwrap()
    );
    reject_sensitive(&safe).unwrap();
}

#[test]
fn unlisted_numeric_token_counts_survive_while_their_string_form_redacts() {
    let counts = json!({"cached_tokens": 7, "thinking_tokens": 1024, "cacheTokens": 3});
    let mut safe = counts.clone();
    sanitize_external_value(&mut safe).unwrap();
    assert_eq!(
        safe, counts,
        "numeric usage counts keep their value and type"
    );
    reject_sensitive(&safe).unwrap();

    let mut strings = json!({"cached_tokens": "fixture-value", "thinking_tokens": "fixture-value"});
    assert!(reject_sensitive(&strings).is_err());
    sanitize_external_value(&mut strings).unwrap();
    assert_eq!(strings["cached_tokens"], "[REDACTED]");
    assert_eq!(strings["thinking_tokens"], "[REDACTED]");
}

#[test]
fn numeric_token_metrics_preserve_representation_without_credential_bypass() {
    let metrics = json!({"max_tokens":12,"input_tokens":34,"token_count":0,"token_usage":1.25,"output_tokens":9007199254740993_u64,"total_tokens":89,"totalTokens":89,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"prompt_tokens":5,"completion_tokens":7,"reasoning_tokens":11});
    let raw = json!({"usage":metrics,"nested":[metrics.clone()]});
    let mut safe = raw.clone();
    sanitize_external_value(&mut safe).unwrap();
    assert!(
        safe == raw,
        "numeric metric values and types must survive sanitation"
    );
    assert!(serde_json::to_vec(&safe).unwrap() == serde_json::to_vec(&raw).unwrap());
    reject_sensitive(&safe).unwrap();
    let once = safe.clone();
    sanitize_external_value(&mut safe).unwrap();
    assert!(safe == once);
    for key in metrics.as_object().unwrap().keys() {
        let mut opaque = json!({key:"fixture-value"});
        sanitize_external_value(&mut opaque).unwrap();
        assert!(
            opaque[key] == "[REDACTED]",
            "opaque metric values must be redacted"
        );
    }
    for key in [
        "token",
        "access_tokens",
        "private_token_count",
        "auth_token_usage",
        "authorization_token_limit",
        "private_key",
        "accessKey",
    ] {
        let mut credential = json!({key:123456});
        sanitize_external_value(&mut credential).unwrap();
        assert!(
            credential[key] == "[REDACTED]",
            "numeric credential values must be redacted"
        );
    }
    let mut usage_object = json!({"token_usage":{"input_tokens":12,"output_tokens":34}});
    sanitize_external_value(&mut usage_object).unwrap();
    assert!(usage_object["token_usage"] == "[REDACTED]");
}

#[test]
fn common_credential_components_redact_opaque_values_with_author_controls() {
    for key in [
        "auth",
        "jwt",
        "pwd",
        "bearer",
        "session_key",
        "signature",
        "clientAuth",
        "HTTP_JWT",
        "HTTPJwt",
        "JWT",
        "client-pwd",
        "Bearer",
        "sessionKey",
        "Session-Key",
        "requestSignature",
    ] {
        for value in [json!("fixture-value"), json!(123456)] {
            let raw = json!({"nested":[{key:value}]});
            assert!(
                reject_sensitive(&raw).is_err(),
                "raw credential component must be refused"
            );
            let mut safe = raw;
            sanitize_external_value(&mut safe).unwrap();
            assert!(safe["nested"][0][key] == "[REDACTED]");
            reject_sensitive(&safe).unwrap();
            let once = safe.clone();
            sanitize_external_value(&mut safe).unwrap();
            assert!(safe == once);
        }
    }
    let control =
        json!({"author":"fixture-value","authority":"fixture-value","coauthor":"fixture-value"});
    assert!(sanitize_external_text("fixture-value") == "fixture-value");
    let mut safe = control.clone();
    sanitize_external_value(&mut safe).unwrap();
    assert!(
        safe == control,
        "author and authority are legitimate components"
    );
    reject_sensitive(&safe).unwrap();
}

#[test]
fn session_key_pairs_are_sensitive_with_native_session_metadata_control() {
    for key in [
        "session_key",
        "sessionKey",
        "Session-Key",
        "HTTP_SESSION_KEY",
    ] {
        for value in [json!("fixture-value"), json!(123456)] {
            let raw = json!({"nested":[{key:value}]});
            assert!(reject_sensitive(&raw).is_err());
            let mut safe = raw;
            sanitize_external_value(&mut safe).unwrap();
            assert!(safe["nested"][0][key] == "[REDACTED]");
            reject_sensitive(&safe).unwrap();
            let once = safe.clone();
            sanitize_external_value(&mut safe).unwrap();
            assert!(safe == once);
        }
    }
    let control = json!({"session":"fixture-value","session_id":"native","key":"fixture-value"});
    let mut safe = control.clone();
    sanitize_external_value(&mut safe).unwrap();
    assert!(safe == control);
    reject_sensitive(&safe).unwrap();
}

#[test]
fn plural_credential_key_pairs_redact_opaque_values_recursively() {
    assert!(sanitize_external_text("fixture-value") == "fixture-value");
    for key in [
        "api_keys",
        "access_keys",
        "private_keys",
        "session_keys",
        "apiKeys",
        "accessKeys",
        "privateKeys",
        "sessionKeys",
        "API_KEYS",
        "session-keys",
    ] {
        for value in [
            json!("fixture-value"),
            json!(["fixture-value", {"label":"opaque-value"}]),
        ] {
            let raw = json!({"nested":[{"details":{key:value}}]});
            assert!(
                reject_sensitive(&raw).is_err(),
                "plural key pair must be refused before sanitation"
            );
            let mut safe = raw;
            sanitize_external_value(&mut safe).unwrap();
            assert!(safe["nested"][0]["details"][key] == "[REDACTED]");
            check_body(&safe).unwrap();
            let once = safe.clone();
            sanitize_external_value(&mut safe).unwrap();
            assert!(safe == once);
        }
    }
}

#[test]
fn plural_key_guard_preserves_lone_keys_native_ids_and_metrics() {
    let control = json!({
        "key":"fixture-value", "keys":["fixture-value"],
        "session":"fixture-value", "session_id":"native-session", "event_id":"native-event",
        "author":"fixture-value", "authority":"fixture-value",
        "metrics":{"max_tokens":12,"input_tokens":34,"token_count":0,"token_usage":1.25,"output_tokens":9007199254740993_u64,"total_tokens":89,"totalTokens":89,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"prompt_tokens":5,"completion_tokens":7,"reasoning_tokens":11}
    });
    let bytes = serde_json::to_vec(&control).unwrap();
    check_body(&control).unwrap();
    let mut safe = control.clone();
    sanitize_external_value(&mut safe).unwrap();
    assert!(safe == control);
    assert!(serde_json::to_vec(&safe).unwrap() == bytes);
    sanitize_external_value(&mut safe).unwrap();
    assert!(safe == control);
}

#[test]
fn redaction_marker_suffix_never_exempts_a_credential() {
    for marker in [
        "[REDACTED]",
        "[REDACTED CREDENTIAL]",
        "[REDACTED PRIVATE KEY]",
    ] {
        let control = format!("token={marker}");
        assert_eq!(sanitize_external_text(&control), control);
        for attack in [
            format!("token=abcdefghijklmnop{marker}"),
            format!("token={marker}abcdefghijklmnop"),
        ] {
            assert!(reject_sensitive(&json!(attack)).is_err());
            assert_eq!(sanitize_external_text(&attack), "token=[REDACTED]");
            let safe = sanitize_external_text(&attack);
            assert_eq!(sanitize_external_text(&safe), safe);
        }
        assert_eq!(sanitize_external_text(&control), control);
    }
}

/// The vectors the server sanitizer runs too (`ai-memory-core::sanitize`), so
/// the two copies cannot drift: credentials split by an invisible character,
/// private-key blocks with and without an end line, and text that must pass
/// through unchanged.
#[test]
fn shared_sanitizer_vectors_hold() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/sanitizer_vectors.json"
    ))
    .unwrap();
    // An entry may be an array of parts joined at run time, so a registry
    // token shape never sits in the fixture as one credential-shaped literal.
    let strings = |key: &str| -> Vec<String> {
        vectors[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| match value.as_array() {
                Some(parts) => parts.iter().map(|part| part.as_str().unwrap()).collect(),
                None => value.as_str().unwrap().to_string(),
            })
            .collect()
    };
    for secret in strings("credentials") {
        let (head, tail) = secret.split_at(secret.len() / 2);
        for invisible in strings("invisibles") {
            let out = sanitize_external_text(&format!("key {head}{invisible}{tail} end"));
            assert!(
                out.contains("[REDACTED") && !out.contains(head) && !out.contains(tail),
                "{invisible:?} inside {secret}: {out:?}"
            );
            assert!(out.starts_with("key ") && out.ends_with(" end"), "{out:?}");
        }
    }
    for field in vectors["credential_fields"].as_array().unwrap() {
        let input = field["input"].as_str().unwrap();
        let out = sanitize_external_text(input);
        assert!(
            out.contains("[REDACTED") && !out.contains(field["secret"].as_str().unwrap()),
            "{input:?} -> {out:?}"
        );
        for kept in field["kept"].as_array().into_iter().flatten() {
            assert!(out.contains(kept.as_str().unwrap()), "{input:?} -> {out:?}");
        }
    }
    let body_line = vectors["key_body_line"].as_str().unwrap();
    for block in vectors["key_blocks"].as_array().unwrap() {
        let input = block["input"].as_str().unwrap();
        let out = sanitize_external_text(input);
        assert!(
            out.contains("[REDACTED PRIVATE KEY]") && !out.contains(body_line),
            "{input:?} -> {out:?}"
        );
        for kept in block["kept"].as_array().unwrap() {
            assert!(out.contains(kept.as_str().unwrap()), "{input:?} -> {out:?}");
        }
    }
    for text in strings("unchanged") {
        assert_eq!(sanitize_external_text(&text), text);
    }
}

/// The auth-word names mirror the server's `auth_header` rule with a flat
/// character class, and `regex` is backtracking-free: an adversarial hyphen
/// run still redacts the secret after it and leaves a harmless header alone.
#[test]
fn auth_word_names_handle_adversarial_hyphen_runs() {
    let long_name = format!("X{}", "-a".repeat(4_000));
    let secret = "F".repeat(40);
    let matching = format!("{long_name}-auth-token: {secret}");
    let out = sanitize_external_text(&matching);
    assert!(out.contains("[REDACTED") && !out.contains(&secret), "{out}");
    let harmless = format!("{long_name}-harmless: {secret}");
    assert_eq!(sanitize_external_text(&harmless), harmless);
}

/// The relay and importer refuse a request URL the scrub would change, so
/// their `ingest_key=<sha256>` idempotency hash must stay as written while
/// an uppercase `*_KEY` assignment and a lowercase `*_token` are redacted.
#[test]
fn env_style_key_names_spare_the_ingest_key_query_parameter() {
    let hash = "0123456789abcdef".repeat(4);
    let url = format!("http://127.0.0.1:49374/hook?event=Stop&agent=codex&ingest_key={hash}");
    assert!(reject_sensitive(&json!(url)).is_ok());
    assert_eq!(sanitize_external_text(&url), url);
    for secret in [format!("INGEST_KEY={hash}"), format!("ingest_token={hash}")] {
        assert!(reject_sensitive(&json!(secret)).is_err(), "{secret}");
        assert!(!sanitize_external_text(&secret).contains(&hash), "{secret}");
    }
}

#[test]
fn characters_that_hide_text_or_split_a_credential_are_removed() {
    let hidden: String = "hidden note"
        .chars()
        .map(|c| char::from_u32(0xe0000 + u32::from(c)).unwrap())
        .collect();
    assert_eq!(
        sanitize_external_text(&format!("visible{hidden} text")),
        "visible text"
    );
    // A control character inside a credential no longer keeps it whole.
    let out = sanitize_external_text("sk-leak-012345\u{0}6789abcdef0123");
    assert_eq!(out, "[REDACTED CREDENTIAL]");
}

/// Control characters are stripped before matching, so a word glued onto a key
/// by a removed character used to keep the key whole: the `aim_`/`ams_` and
/// `AKIA` rules required a left word boundary the removal had destroyed, and
/// `amk_` had no rule (GHSA-6pmr-q79m-87vp, item 5, the client mirror). The
/// own-prefix and GitHub rules are now left-unanchored; AWS accepts a
/// percent-encoded byte.
#[test]
fn a_key_glued_onto_a_word_by_a_stripped_character_is_still_redacted() {
    let tail = "FAKEfake0123-_xy".repeat(3); // 48 base64url chars, > the 40 floor
    for prefix in ["aim_", "ams_", "amk_"] {
        let key = format!("{prefix}{tail}");
        for glued in [
            format!("title\u{7}{key}"),      // a removed BEL
            format!("title\u{1b}[32m{key}"), // a removed ANSI escape
            format!("word{key}"),            // a letter directly before it
        ] {
            let out = sanitize_external_text(&glued);
            assert!(
                out.contains("[REDACTED CREDENTIAL]") && !out.contains(&tail),
                "glued key must be redacted: {glued:?} -> {out:?}"
            );
        }
    }
    // A GitHub token glued onto a word by a removed BEL, and an AWS key behind
    // a percent-encoded byte.
    for (input, leaked) in [
        ("word\u{7}ghp_FAKE0123456789ABCDEFGHIJ0123", "ghp_FAKE"),
        ("url?k=%20AKIAFAKEFAKEFAKEFAKE", "FAKEFAKE"),
    ] {
        let out = sanitize_external_text(input);
        assert!(
            out.contains("[REDACTED CREDENTIAL]") && !out.contains(leaked),
            "credential must be redacted: {input:?} -> {out:?}"
        );
    }
}

/// Overlapping credential and bearer rules must merge spans before rewriting so
/// inner matches never inject `[` and leave outer prefix/suffix fragments in
/// clear, and one-layer JSON string escapes (`\u0069`, `\u200b`) must not hide
/// a credential or let an earlier `Bearer` swallow a later one
/// (GHSA-m7mm-crc8-ffcq).
#[test]
fn overlapping_credential_and_bearer_rules_leave_no_clear_fragment() {
    let z19 = "Z".repeat(19);
    let a20 = "A".repeat(20);
    let z42 = "Z".repeat(42);

    // 1. `sk-…` embedded inside an `aim_…` key.
    let aim_with_sk = format!("wordaim_{z19}_sk-{a20}");
    let out = sanitize_external_text(&aim_with_sk);
    assert_eq!(out, "word[REDACTED CREDENTIAL]");
    assert!(!out.contains(&z19) && !out.contains(&a20) && !out.contains("aim_"));
    assert_eq!(sanitize_external_text(&out), out);

    // 2. `aim_…` inside a `Bearer` token with a `.YYYYYYY` suffix.
    let bearer_aim = format!("Authorization: Bearer aim_{z42}A.YYYYYYY");
    let out = sanitize_external_text(&bearer_aim);
    assert_eq!(out, "Authorization: Bearer [REDACTED CREDENTIAL]");
    assert!(!out.contains(&z42) && !out.contains("YYYYYYY") && !out.contains("aim_"));
    assert_eq!(sanitize_external_text(&out), out);

    // 3. One-layer JSON-escaped prefix (`a\u0069m_…`).
    let escaped_aim = format!(r#""a\u0069m_{z42}A""#);
    let out = sanitize_external_text(&escaped_aim);
    assert_eq!(out, r#""[REDACTED CREDENTIAL]""#);
    assert!(!out.contains(&z42));
    assert_eq!(sanitize_external_text(&out), out);

    // 4. JSON string escaping both an invisible boundary (`\u200b`) and a
    // prefix letter (`\u0069`).
    let escaped_bearer = format!(r#""Bearer ABCDEFGH\u200bBearer a\u0069m_{z42}A=YYYYYYY""#);
    let out = sanitize_external_text(&escaped_bearer);
    assert!(
        !out.contains("ABCDEFGH")
            && !out.contains(&z42)
            && !out.contains("YYYYYYY")
            && !out.contains(r"a\u0069m_"),
        "{escaped_bearer} -> {out}"
    );
    assert!(
        serde_json::from_str::<Value>(&out).is_ok(),
        "redaction must preserve valid JSON: {out}"
    );
    assert_eq!(sanitize_external_text(&out), out);

    // Controls: Bearer-only emits `[REDACTED]`, and benign text stays unchanged.
    let bearer_only = sanitize_external_text("Authorization: Bearer abcdefghijklmnop");
    assert_eq!(bearer_only, "Authorization: Bearer [REDACTED]");
    assert_eq!(sanitize_external_text(&bearer_only), bearer_only);

    let benign = "wordaim_short and ordinary prose";
    assert_eq!(sanitize_external_text(benign), benign);
}

#[test]
fn scrubs_gitlab_npm_and_pypi_tokens_and_leaves_lookalikes_alone() {
    let gl_tail = "FAKEfake0123456789ab";
    for prefix in [
        "glpat", "gldt", "glrt", "glrtr", "glcbt", "glptt", "glft", "glwt", "gloas", "glsoat",
        "glagent", "glffct",
    ] {
        let raw = format!("--token {prefix}-{gl_tail}");
        assert_eq!(
            sanitize_external_text(&raw),
            "--token [REDACTED CREDENTIAL]",
            "{raw}"
        );
        let routable = format!("--token {prefix}-{gl_tail}.01.1a2b3c4d5");
        assert_eq!(
            sanitize_external_text(&routable),
            "--token [REDACTED CREDENTIAL]",
            "{routable}"
        );
    }

    let glpat = format!("{}-{gl_tail}", "glpat");
    let glpat_routable = format!("{glpat}.01.1a2b3c4d5");
    let npm_tok = format!("{}_{}", "npm", "FAKEfake0123456789abcdefghijklmnopqr");
    let pypi_tok = format!(
        "{}-{}{}",
        "pypi", "AgEIcHlwaS5vcmc", "FAKEfake0123456789FAKEfake0123456789abcdefghij"
    );
    let testpypi_tok = format!(
        "{}-{}{}",
        "pypi", "AgENdGVzdC5weXBpLm9yZw", "FAKEfake0123456789FAKEfake0123456789"
    );

    for (raw, expected) in [
        (
            format!("Private-Token: {glpat_routable}"),
            "Private-Token: [REDACTED CREDENTIAL]",
        ),
        (
            format!("Used {glpat} in CI."),
            "Used [REDACTED CREDENTIAL] in CI.",
        ),
        (
            format!("Used {glpat_routable}."),
            "Used [REDACTED CREDENTIAL].",
        ),
        (
            format!("npm token revoke {npm_tok}"),
            "npm token revoke [REDACTED CREDENTIAL]",
        ),
        (
            format!("uv publish --token {pypi_tok}"),
            "uv publish --token [REDACTED CREDENTIAL]",
        ),
        (
            format!("poetry config pypi-token.testpypi {testpypi_tok}"),
            "poetry config pypi-token.testpypi [REDACTED CREDENTIAL]",
        ),
    ] {
        assert_eq!(sanitize_external_text(&raw), expected, "{raw}");
        assert!(reject_sensitive(&json!(raw)).is_err(), "{raw}");
    }

    let short_glpat = format!("replace {}-xxxx with your token", "glpat");
    let glimt_slug = format!(
        "https://example.com/sport/bodo-{}-{}",
        "glimt", "wins-the-champions-league-final"
    );
    for control in [
        short_glpat.as_str(),
        glimt_slug.as_str(),
        "npm_config_cache=/home/user/.npm npm_lifecycle_event=build",
        "uses: pypa/gh-action-pypi-publish@release/v1",
        "docs/pypi-trusted-publishing-with-github-actions-and-oidc-tokens.md",
    ] {
        assert_eq!(sanitize_external_text(control), control, "{control}");
        assert!(reject_sensitive(&json!(control)).is_ok(), "{control}");
    }
}

/// A redacted JSON fragment at the end of a value used to change again on a
/// second scrub, so `check_body` refused what the scrub had just produced and
/// the relay and importer rejected the whole input file.
#[test]
fn a_scrubbed_body_always_passes_the_delivery_check() {
    for text in [
        r#"{"password":"hunter2hunter2"}"#,
        r#"cfg {"db_password":"hunter2hunter2"}"#,
        r#"{"a":{"clientSecret":"hunter2hunter2"}}"#,
        "export DB_PASSWORD='hunter2hunter2'; next",
    ] {
        let mut body = json!({"session_id": "s", "cwd": "/w", "prompt": text});
        assert!(check_body(&body).is_err(), "raw body must be refused");
        sanitize_external_value(&mut body).unwrap();
        check_body(&body).unwrap();
        assert!(!body.to_string().contains("hunter2"), "{body}");
        assert_eq!(body["session_id"], "s");
    }
}

/// Outputs recorded from the 3.7.5 binary. The relay hashes this function's
/// result to recognize a body that release recorded, so it must not follow
/// later rule changes.
#[test]
fn the_3_7_5_scrub_reproduces_what_that_release_recorded() {
    let url = ["postgres", "://app:pw12345@db/app"].concat();
    for (raw, recorded) in [
        ("DB_PASSWORD=hunter2hunter2", "DB_PASSWORD=hunter2hunter2"),
        (url.as_str(), url.as_str()),
        ("password=hunter2hunter2 ok", "password=[REDACTED] ok"),
        ("Bearer abcdefghijklmnop", "Bearer [REDACTED]"),
        ("which test fails?", "which test fails?"),
    ] {
        assert_eq!(
            sanitize_as_v3_7_5(&json!({"prompt": raw})).unwrap(),
            json!({"prompt": recorded})
        );
    }
    // The current rules redact the first two; that gap is why this exists.
    for raw in ["DB_PASSWORD=hunter2hunter2", url.as_str()] {
        assert_ne!(sanitize_external_text(raw), raw);
    }
    assert!(sanitize_as_v3_7_5(&json!({"Bearer abcdefghijklmnop": 1})).is_none());
}

/// Issue #3321: a removed control character or escape sequence is a word
/// boundary, like on the server: a credential glued to a word by one is
/// redacted, also when another removed character sits inside it, and the
/// ordinary text around it is kept.
#[test]
fn a_removed_character_is_a_word_boundary_like_on_the_server() {
    for (input, secret, kept) in [
        (
            "cfg\u{7}API_KEY=abc\u{7}defghi rest",
            "defghi",
            vec!["cfg", " rest"],
        ),
        (
            "x\u{7}DB_PA\u{7}SS=FAKEfake0123 y",
            "FAKEfake0123",
            vec!["x", " y"],
        ),
        (
            "q\u{1b}[0mAKIAFAKE\u{7}FAKEFAKEFAKE end",
            "FAKEFAKE",
            vec!["q", " end"],
        ),
        (
            "a \u{7}AKIAFAKEFAKE\u{7}FAKEFAKE\u{1b}[0mtail",
            "FAKEFAKE",
            vec!["tail"],
        ),
        (
            "run\u{7}curl -u admin:FAKEfake0123 https://x.test",
            "FAKEfake0123",
            vec!["run"],
        ),
        (
            "pwd=\"has two words\"\u{1b}[0mnext",
            "two words",
            vec!["next"],
        ),
        (
            "-----BEGIN PRIVATE KEY-----\nAAAAAAAAAAAAAAAAAAAAAAAA\u{1b}[0m_rest",
            "AAAAAAAAAAAAAAAAAAAAAAAA",
            vec![],
        ),
    ] {
        let out = sanitize_external_text(input);
        assert!(
            out.contains("[REDACTED") && !out.contains(secret),
            "{input:?} -> {out:?}"
        );
        for kept in kept {
            assert!(out.contains(kept), "{input:?} -> {out:?}");
        }
    }
    // Controls: escape sequences go whole, and text with no credential keeps
    // every visible character.
    assert_eq!(
        sanitize_external_text("status \u{1b}[32mOK\u{1b}[0m, word\u{7}play"),
        "status OK, wordplay"
    );
    // The 3.7.5 rules keep that release's output: only the ESC goes.
    assert_eq!(
        sanitize_as_v3_7_5(&json!({"p": "a\u{1b}[0mb"})).unwrap(),
        json!({"p": "a[0mb"})
    );
}

/// Issue #3321: the boundary pass stays linear on one long line full of
/// removed characters. A 16x longer line must cost well under 16x16 the time;
/// the ratio, not wall time, is asserted.
#[test]
fn boundary_scrub_is_linear_on_one_long_line() {
    for (unit, tail) in [
        ("a\u{1b}[0m", "=FAKEfake0123456789"),
        ("A\u{7}", "_PASS=/srv/data"),
        ("a\"\u{1b}[0m", ""),
        ("x\u{7}--password=\"", ""),
        ("q\u{7}AKIA", ""),
        ("PWD\u{7}", "_PASS=/srv/data"),
        ("k-\u{7}", "=FAKEfake0123456789"),
        ("\u{1b}[AKIAFAKEFAKEFAKEFAKE \u{1b}PASSWORD=x ", ""),
        // `.netrc` entries that never reach a password, and `_auth` runs
        // without an encoded `:`.
        ("machine a.example\n  # c\n login d ", ""),
        ("\u{7}default login c password word ", ""),
        ("_auth=\"auth\":QUFB", ""),
    ] {
        let time = |bytes: usize, runs: usize| {
            let payload = format!("{}{tail}", unit.repeat(bytes / unit.len()));
            (0..runs)
                .map(|_| {
                    let start = std::time::Instant::now();
                    let _ = sanitize_external_text(&payload);
                    start.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        // Both sides take the best of three runs, so one slow run on a
        // loaded CI machine does not decide the ratio.
        let small = time(8 * 1024, 3);
        let large = time(128 * 1024, 3);
        assert!(
            large < small * 32,
            "{unit:?}+{tail:?} grew super-linearly: {small:?} -> {large:?}"
        );
    }
}

/// #3346: every input the 3.8.4 server or client scrub redacted, recorded in
/// the fixture core's copy of this test reads too, stays redacted here,
/// including credentials glued directly after a terminal escape sequence
/// (`\x1bPASSWORD=…`, `\x1b[AKIA…`) whose last byte the escape used to take.
#[test]
fn nothing_the_3_8_4_release_redacted_is_left_visible() {
    let doc: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/sanitizer_baseline_3_8_4.json"
    ))
    .unwrap();
    let join = |value: &Value| -> String {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|part| part.as_str().unwrap())
            .collect()
    };
    let mut checked = 0;
    for case in doc["cases"].as_array().unwrap() {
        let name = case["case"].as_str().unwrap();
        // Operator patterns exist on the server only.
        if name.starts_with("custom")
            || !(case["server"].as_bool().unwrap() || case["client"].as_bool().unwrap())
        {
            continue;
        }
        let (input, fragment) = (join(&case["input"]), join(&case["fragment"]));
        let out = sanitize_external_text(&input);
        assert!(!out.contains(&fragment), "{name}: {input:?} -> {out:?}");
        checked += 1;
    }
    assert!(checked > 350, "only {checked} recorded cases");
}

/// #3365: client scrub treats spelled terminal escapes as token boundaries,
/// preserves keys (no R2 truncation) and markers on re-scrub, and stays linear.
#[test]
fn spelled_escapes_act_as_client_boundaries_and_preserve_keys() {
    let aws = concat!("AKIA", "FAKEFAKEFAKEFAKE");
    let pass = "FAKEfake0123456789";

    // R2: client keeps the key intact (`\eapi_key=[REDACTED]`, not `…_key=…`).
    let api_in = format!(r#"prefix \eapi_key={pass} suffix"#);
    let api_out = sanitize_external_text(&api_in);
    assert!(!api_out.contains(pass), "{api_out:?}");
    assert!(api_out.contains(r#"\eapi_key=[REDACTED]"#), "{api_out:?}");
    assert_eq!(sanitize_external_text(&api_out), api_out);

    for (input, secret) in [
        (format!(r#"{{"stdout":"ok\u001b[0m{aws}"}}"#), aws),
        (format!(r#"{{"stdout":"ok\\u001b[0m{aws}"}}"#), aws),
        (format!(r#"{{"stdout":"ok\u001b\u005b0m{aws}"}}"#), aws),
        (format!(r#"ok\x1b[1;2{aws} end"#), aws),
        (format!(r#"ok\033[32mDB_PASS={pass} end"#), pass),
        (format!(r#"ok\x1bPASSWORD={pass} end"#), pass),
        (format!("ok\x1b\\u001b[0m{aws} end"), aws),
        (format!("ok\x1b\\ePASSWORD={pass} end"), pass),
        (format!(r#"ok\x1b[0m{aws}[REDACTED]"#), aws),
        // Right-delimited credentials glued before caret-CSI `^[[0m`.
        (r#"{"password":"hunt3r"^[[0m}"#.to_owned(), "hunt3r"),
        (
            r#"{"password":"my secret pass"^[[0m}"#.to_owned(),
            "my secret pass",
        ),
        (r#"{'password': 'k#9Lm$2q'^[[0m}"#.to_owned(), "k#9Lm$2q"),
        (
            concat!(
                "-----BEGIN ",
                "PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA^[[0m"
            )
            .to_owned(),
            "b3BlbnNzaC1rZXktdjEAAAAA",
        ),
        // Decoded `\u001b\u005b0m` followed by `Default_Ignorable` + split credential.
        (
            format!(
                "ok\\u001b\\u005b0m\u{200b}AK\u{200b}IA{}",
                "FAKEFAKEFAKEFAKE"
            ),
            "FAKEFAKEFAKEFAKE",
        ),
        (
            format!(
                "ok\\u001b\\u005b0m\u{200b}sk-leak-\u{200b}{}",
                "0123456789abcdef0123"
            ),
            "0123456789abcdef0123",
        ),
        // Earlier failing `.netrc` prefix must never poison a later valid entry.
        (
            "a\\emachine foo a\\emachine real.example.com login ci password OLDfake0123\n+password NEWsecret999"
                .to_owned(),
            "NEWsecret999",
        ),
        (
            "a\x07machine foo a\x07machine real.example.com login ci password OLDfake0123\n+password NEWsecret999"
                .to_owned(),
            "NEWsecret999",
        ),
        (
            "a\\emachine bad host\n# a\\emachine real.example.com\nlogin ci\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\x07machine bad host\n# a\x07machine real.example.com\nlogin ci\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\\emachine bad login ci\n# a\\emachine real.example.com login ci\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\x07machine bad login ci\n# a\x07machine real.example.com login ci\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\\emachine a.b account ops\n# a\\emachine b.c\nlogin ci\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\x07machine a.b account ops\n# a\x07machine b.c\nlogin ci\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\\emachine a.b login ci account ops\n# a\\emachine b.c login ci\naccount ops\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\x07machine a.b login ci account ops\n# a\x07machine b.c login ci\naccount ops\npassword secretpassword"
                .to_owned(),
            "secretpassword",
        ),
        (
            "a\\edefault password\n# a\\emachine a.b password\nFAKEfake0123".to_owned(),
            "FAKEfake0123",
        ),
        (
            "a\x07default password\n# a\x07machine a.b password\nFAKEfake0123".to_owned(),
            "FAKEfake0123",
        ),
    ] {
        let out = sanitize_external_text(&input);
        assert!(!out.contains(secret), "{input:?} -> {out:?}");
        let twice = sanitize_external_text(&out);
        assert!(!twice.contains(secret), "re-scrub leaked: {twice:?}");
        assert_eq!(
            sanitize_external_text(&twice),
            twice,
            "did not stabilize: {twice:?}"
        );
    }

    // Credential-free controls must stay byte-for-byte intact.
    for clean in [
        "SHADOW_PASS = createPass(^[[0mgl)",
        "FIRST_PASS = auto(^[[0m)",
        r#"\Qprefix\Ebearer something123"#,
        r#"C:\Esk-learn-pipeline-tuning"#,
    ] {
        assert_eq!(sanitize_external_text(clean), clean, "{clean:?}");
    }

    // Linear timing on spelled escapes (including hostile `.netrc` inputs).
    for (unit, tail) in [
        (r#"a\x1b[0m"#, "=FAKEfake0123456789"),
        (r#"a\u001b[0m"#, "=FAKEfake0123456789"),
        (r#"a\e"#, "=FAKEfake0123456789"),
        (r#"\x1b[0"#, "=FAKEfake0123456789"),
        ("a\\emachine a.b\n# ", ""),
        ("a\\edefault\n# ", ""),
        ("a\\emachine a.b login ci password $PASS ", ""),
        ("a\\emachine ", " password"),
        ("a\\emachine ", "x\n+password"),
        ("a\\emachine", " password"),
    ] {
        let time = |bytes: usize, runs: usize| {
            let payload = format!("{}{tail}", unit.repeat(bytes / unit.len()));
            (0..runs)
                .map(|_| {
                    let start = std::time::Instant::now();
                    let _ = sanitize_external_text(&payload);
                    start.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        let small = time(8 * 1024, 3);
        let large = time(128 * 1024, 3);
        assert!(
            large < small * 32,
            "client spelled-escape scrub for {unit:?}+{tail:?} grew super-linearly: {small:?} -> {large:?}"
        );
    }

    // Fuzz: spelled escapes + raw escapes + markers + UTF-8 stay panic-free,
    // idempotent, and keep markers whole.
    let pieces = [
        r#"\u001b"#,
        r#"\\u001b"#,
        r#"\u0007"#,
        r#"\x1b"#,
        r#"\x07"#,
        r#"\033"#,
        r#"\e"#,
        "[0m",
        "[1;2",
        "^[[0m",
        "\x1b",
        "\x1b\\",
        "\x1b[0m",
        "\\",
        " ",
        "é",
        "password=",
        "api_key=",
        "DB_PASS=",
        "FAKEfake0123456789",
        concat!("AKIA", "FAKEFAKEFAKEFAKE"),
        concat!("sk-leak-", "0123456789abcdef0123"),
        "[REDACTED]",
        "[REDACTED CREDENTIAL]",
        "tail",
    ];
    let mut seed: u64 = 0x3365_c11e_0001;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let assert_client_markers_whole = |input: &str, out: &str, check_tails: bool| {
        if check_tails {
            assert!(
                !out.contains(" CREDENTIAL]") || out.contains("[REDACTED CREDENTIAL]"),
                "dangling CREDENTIAL]: {input:?} -> {out:?}"
            );
            assert!(
                !out.contains(" PRIVATE KEY]") || out.contains("[REDACTED PRIVATE KEY]"),
                "dangling PRIVATE KEY]: {input:?} -> {out:?}"
            );
        }
        let mut at = 0;
        while let Some(rel) = out[at..].find("[REDACTED") {
            let start = at + rel;
            let rest = &out[start + "[REDACTED".len()..];
            let len = if rest.starts_with(']') {
                1
            } else if rest.starts_with(" CREDENTIAL]") {
                " CREDENTIAL]".len()
            } else if rest.starts_with(" PRIVATE KEY]") {
                " PRIVATE KEY]".len()
            } else {
                panic!("broken client marker at {start}: {input:?} -> {out:?}");
            };
            at = start + "[REDACTED".len() + len;
        }
    };
    for _ in 0..4_000 {
        let len = 1 + (next() % 10) as usize;
        let input: String = (0..len)
            .map(|_| pieces[(next() % pieces.len() as u64) as usize])
            .collect();
        let has_raw_esc = input.contains('\x1b');
        let once = sanitize_external_text(&input);
        let twice = sanitize_external_text(&once);
        assert_client_markers_whole(&input, &once, !has_raw_esc);
        assert_client_markers_whole(&once, &twice, !has_raw_esc);
        for secret in [
            "FAKEfake0123456789",
            concat!("AKIA", "FAKEFAKEFAKEFAKE"),
            concat!("sk-leak-", "0123456789abcdef0123"),
        ] {
            if !once.contains(secret) {
                assert!(
                    !twice.contains(secret),
                    "secret reappeared on client re-scrub: {input:?} -> {once:?} -> {twice:?}"
                );
            }
        }
    }
}
