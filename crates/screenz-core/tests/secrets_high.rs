//! Tests for High-confidence secret detectors, masking, word spans, and output safety.
//!
//! All synthetic secret values are constructed at runtime from parts so no literal in
//! this file matches any secret detector.

use screenz_core::secrets::{
    Confidence, Finding, Options, SecretKind, WordSpan, find_and_mask, find_secrets, mask_secrets,
    words_for_finding,
};

fn high_only() -> Options {
    Options::new().with_medium(false)
}

fn join_parts(parts: &[&str]) -> String {
    let mut s = String::new();
    for p in parts {
        s.push_str(p);
    }
    s
}

fn gen_alnum(len: usize, seed: u8) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut out = String::with_capacity(len);
    for i in 0..len {
        let idx = (i * 7 + seed as usize * 13 + 5) % ALPHABET.len();
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn gen_upper_alnum(len: usize, seed: u8) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity(len);
    for i in 0..len {
        let idx = (i * 5 + seed as usize * 11 + 3) % ALPHABET.len();
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn gen_b64url(len: usize, seed: u8) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    let mut out = String::with_capacity(len);
    for i in 0..len {
        let idx = (i * 9 + seed as usize * 7 + 2) % ALPHABET.len();
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn gen_hex(len: usize, seed: u8) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(len);
    for i in 0..len {
        let idx = (i * 3 + seed as usize * 5 + 1) % ALPHABET.len();
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn synth_aws_key(prefix_a: &str, prefix_b: &str) -> String {
    format!("{prefix_a}{prefix_b}{}", gen_upper_alnum(16, 1))
}

fn synth_github_classic(kind: char) -> String {
    format!("gh{kind}_{}", gen_alnum(36, 2))
}

fn synth_github_fine_grained() -> String {
    format!(
        "{}_{}_{}",
        join_parts(&["git", "hub_pat"]),
        gen_alnum(22, 3),
        gen_alnum(59, 4)
    )
}

fn synth_gitlab_pat() -> String {
    format!("{}{}-{}", "gl", "pat", gen_alnum(20, 5))
}

fn synth_slack_token(kind: char) -> String {
    format!("xox{kind}-1234567890-123456789012-{}", gen_alnum(24, 6))
}

fn synth_slack_app_token() -> String {
    format!(
        "{}-1-A0123456789-1234567890123-{}",
        join_parts(&["xa", "pp"]),
        gen_hex(32, 7)
    )
}

fn synth_slack_webhook() -> String {
    format!(
        "https://{}.slack.com/{}/T{}/B{}/{}",
        "hooks",
        "services",
        gen_upper_alnum(9, 8),
        gen_upper_alnum(9, 9),
        gen_alnum(24, 10)
    )
}

fn synth_stripe(prefix: &str, env: &str) -> String {
    format!("{prefix}_{env}_{}", gen_alnum(24, 11))
}

fn synth_google_key() -> String {
    format!("{}{}{}", "AI", "za", gen_b64url(35, 12))
}

fn synth_openai_proj() -> String {
    format!("{}-{}-{}", "sk", "proj", gen_b64url(48, 13))
}

fn synth_openai_legacy() -> String {
    format!(
        "{}-{}T3Bl{}FJ{}",
        "sk",
        gen_alnum(20, 14),
        "bk",
        gen_alnum(20, 15)
    )
}

fn synth_anthropic() -> String {
    format!("{}-{}-api03-{}", "sk", "ant", gen_b64url(64, 16))
}

fn synth_npm() -> String {
    format!("{}_{}", "npm", gen_alnum(36, 17))
}

fn synth_pypi() -> String {
    format!("{}-{}cHlwaS5vcmc{}", "pypi", "AgEI", gen_b64url(64, 18))
}

fn synth_sendgrid() -> String {
    format!("{}.{}.{}", "SG", gen_b64url(22, 19), gen_b64url(43, 20))
}

fn synth_twilio() -> String {
    format!("{}{}", "SK", gen_hex(32, 21))
}

fn synth_jwt() -> String {
    // Header: {"alg":"HS256","typ":"JWT"} -> base64url built in parts.
    let header = join_parts(&["eyJ", "hbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"]);
    let payload = join_parts(&["eyJ", "zdWIiOiIxMjM0NTY3ODkwIn0"]);
    let sig = gen_b64url(43, 22);
    format!("{header}.{payload}.{sig}")
}

fn synth_pem(label: &str, with_end: bool) -> String {
    let b = join_parts(&["-----", "BEGIN ", label, "-----"]);
    let body = format!("{}\n{}", gen_alnum(64, 23), gen_alnum(48, 24));
    if with_end {
        let e = join_parts(&["-----", "END ", label, "-----"]);
        format!("{b}\n{body}\n{e}")
    } else {
        format!("{b}\n{body}")
    }
}

fn synth_azure_key_value() -> String {
    format!("{}=={}", gen_alnum(86, 25), "")
}

/// Asserts that `secret` is detected in every common surrounding format with exact span.
fn assert_detected_in_contexts(secret: &str, kind: SecretKind, conf: Confidence, opts: &Options) {
    let contexts = [
        secret.to_owned(),
        format!("prefix {secret}"),
        format!("{secret} suffix"),
        format!("{{\"val\":\"{secret}\"}}"),
        format!("val: {secret}\n"),
        format!("VAL={secret}\n"),
        format!("export VAL=\"{secret}\""),
        format!("$env:VAL = '{secret}'"),
        format!("X-Custom: {secret}\r\n"),
        format!("https://example.test/path?q={secret}&p=1"),
        format!("e14 edt \"Field\" = \"{secret}\" @10,20,300,50"),
        format!("é{secret}日本語"),
    ];

    for (idx, ctx) in contexts.iter().enumerate() {
        let findings = find_secrets(ctx, opts);
        let matching: Vec<&Finding> = findings
            .iter()
            .filter(|f| f.kind == kind && f.confidence == conf)
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "context #{idx} failed for kind {kind}: got {findings:?}"
        );
        let f = matching[0];
        assert_eq!(
            &ctx[f.start..f.end],
            secret,
            "context #{idx} span mismatch for kind {kind}"
        );
        let masked = mask_secrets(ctx, &findings);
        assert!(
            !masked.contains(secret),
            "context #{idx} still contains value after masking"
        );
        assert!(
            find_secrets(&masked, opts).is_empty(),
            "context #{idx} mask output was not idempotent for kind {kind}"
        );
    }
}

#[test]
fn high_detectors_positive_across_contexts() {
    let opts = high_only();

    assert_detected_in_contexts(
        &synth_aws_key("AK", "IA"),
        SecretKind::AwsAccessKeyId,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_aws_key("AS", "IA"),
        SecretKind::AwsAccessKeyId,
        Confidence::High,
        &opts,
    );
    for ch in ['p', 'o', 'u', 's', 'r'] {
        assert_detected_in_contexts(
            &synth_github_classic(ch),
            SecretKind::GithubToken,
            Confidence::High,
            &opts,
        );
    }
    assert_detected_in_contexts(
        &synth_github_fine_grained(),
        SecretKind::GithubToken,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_gitlab_pat(),
        SecretKind::GitlabToken,
        Confidence::High,
        &opts,
    );
    // Routable GitLab PAT
    let routable_gl = format!(
        "{}{}-{}.{}",
        "gl",
        "pat",
        gen_b64url(36, 30),
        gen_alnum(10, 31)
    );
    assert_detected_in_contexts(
        &routable_gl,
        SecretKind::GitlabToken,
        Confidence::High,
        &opts,
    );

    for ch in ['b', 'p', 'a', 'r', 's'] {
        assert_detected_in_contexts(
            &synth_slack_token(ch),
            SecretKind::SlackToken,
            Confidence::High,
            &opts,
        );
    }
    assert_detected_in_contexts(
        &synth_slack_app_token(),
        SecretKind::SlackToken,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_slack_webhook(),
        SecretKind::SlackWebhook,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_stripe("sk", "live"),
        SecretKind::StripeKey,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_stripe("rk", "live"),
        SecretKind::StripeKey,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_google_key(),
        SecretKind::GoogleApiKey,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_openai_proj(),
        SecretKind::OpenAiApiKey,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_openai_legacy(),
        SecretKind::OpenAiApiKey,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_anthropic(),
        SecretKind::AnthropicApiKey,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(&synth_npm(), SecretKind::NpmToken, Confidence::High, &opts);
    assert_detected_in_contexts(
        &synth_pypi(),
        SecretKind::PypiToken,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(
        &synth_sendgrid(),
        SecretKind::SendGridApiKey,
        Confidence::High,
        &opts,
    );
    assert_detected_in_contexts(&synth_jwt(), SecretKind::Jwt, Confidence::High, &opts);
}

#[test]
fn stripe_test_key_respects_medium_option() {
    let test_key = synth_stripe("sk", "test");
    assert!(find_secrets(&test_key, &high_only()).is_empty());

    let findings = find_secrets(&test_key, &Options::default());
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, SecretKind::StripeKey);
    assert_eq!(findings[0].confidence, Confidence::Medium);
    assert_eq!(&test_key[findings[0].start..findings[0].end], test_key);
}

#[test]
fn pem_private_key_complete_and_truncated() {
    let opts = high_only();
    for label in [
        "PRIVATE KEY",
        "RSA PRIVATE KEY",
        "EC PRIVATE KEY",
        "OPENSSH PRIVATE KEY",
    ] {
        let full = synth_pem(label, true);
        let wrapped = format!("before\n{full}\nafter");
        let findings = find_secrets(&wrapped, &opts);
        assert_eq!(findings.len(), 1, "label {label}");
        assert_eq!(findings[0].kind, SecretKind::PrivateKey);
        assert_eq!(&wrapped[findings[0].start..findings[0].end], full);

        let masked = mask_secrets(&wrapped, &findings);
        assert_eq!(masked, "before\n[secret:private_key]\nafter");
        assert!(find_secrets(&masked, &opts).is_empty());
    }

    // Truncated block reaching EOF (no END line)
    let trunc = synth_pem("RSA PRIVATE KEY", false);
    let wrapped = format!("header\n{trunc}");
    let findings = find_secrets(&wrapped, &opts);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, SecretKind::PrivateKey);
    assert_eq!(&wrapped[findings[0].start..findings[0].end], trunc);

    // Header alone without body must not trigger
    let prose = format!(
        "Keys start with {} and end with {}.",
        join_parts(&["-----", "BEGIN PRIVATE KEY", "-----"]),
        join_parts(&["-----", "END PRIVATE KEY", "-----"])
    );
    assert!(find_secrets(&prose, &opts).is_empty());
}

#[test]
fn azure_storage_account_key_extracts_value_only() {
    let opts = high_only();
    let val = synth_azure_key_value();
    let conn = format!(
        "DefaultEndpointsProtocol=https;AccountName=demoacct;Account{}={val};EndpointSuffix=core.windows.net",
        "Key"
    );
    let findings = find_secrets(&conn, &opts);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, SecretKind::AzureStorageKey);
    assert_eq!(findings[0].confidence, Confidence::High);
    assert_eq!(&conn[findings[0].start..findings[0].end], val);

    let masked = mask_secrets(&conn, &findings);
    let expected_sub = format!(
        "Account{}=[secret:azure_storage_key];EndpointSuffix=",
        "Key"
    );
    assert!(masked.contains(&expected_sub));
    assert!(find_secrets(&masked, &opts).is_empty());
}

#[test]
fn url_password_extracts_password_only_and_skips_placeholders() {
    let opts = high_only();
    let pwd = format!("{}9x!Q2", "S3cr");
    let url = format!("https://alice:{pwd}@db.example.test:5432/app?ssl=true");
    let findings = find_secrets(&url, &opts);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, SecretKind::UrlPassword);
    assert_eq!(findings[0].confidence, Confidence::High);
    assert_eq!(&url[findings[0].start..findings[0].end], pwd);

    let masked = mask_secrets(&url, &findings);
    assert_eq!(
        masked,
        "https://alice:[secret:url_password]@db.example.test:5432/app?ssl=true"
    );
    assert!(find_secrets(&masked, &opts).is_empty());

    // GitHub token inside a URL password resolves to a single GithubToken finding
    let ghp = synth_github_classic('p');
    let gh_url = format!("https://x-access-token:{ghp}@github.com/org/repo.git");
    let gh_findings = find_secrets(&gh_url, &opts);
    assert_eq!(gh_findings.len(), 1);
    assert_eq!(gh_findings[0].kind, SecretKind::GithubToken);
    assert_eq!(&gh_url[gh_findings[0].start..gh_findings[0].end], ghp);

    // Placeholders and empty passwords must not match
    let ignored = [
        "https://alice:@example.test/app",
        "https://alice:****@example.test/app",
        "https://alice:password@example.test/app",
        "https://alice:changeme@example.test/app",
        "https://alice:<redacted>@example.test/app",
        "https://alice:${DB_PASS}@example.test/app",
        "https://alice:{{pass}}@example.test/app",
        "https://alice:[secret:url_password]@example.test/app",
        "https://example.test/path:with:colons",
    ];
    for case in ignored {
        assert!(
            find_secrets(case, &opts).is_empty(),
            "URL should not trigger: {case}"
        );
    }
}

#[test]
fn auth_header_bearer_and_basic_extract_value_only() {
    let opts = high_only();
    let bearer_val = gen_b64url(32, 40);
    let basic_val = format!("{}==", gen_alnum(22, 41));

    let bearer_hdr = format!("{}ization: {} {bearer_val}\r\n", "Author", "Bearer");
    let f1 = find_secrets(&bearer_hdr, &opts);
    assert_eq!(f1.len(), 1);
    assert_eq!(f1[0].kind, SecretKind::AuthHeader);
    assert_eq!(&bearer_hdr[f1[0].start..f1[0].end], bearer_val);

    let basic_hdr = format!("\"{}ization\": \"{} {basic_val}\"", "Author", "Basic");
    let f2 = find_secrets(&basic_hdr, &opts);
    assert_eq!(f2.len(), 1);
    assert_eq!(f2[0].kind, SecretKind::AuthHeader);
    assert_eq!(&basic_hdr[f2[0].start..f2[0].end], basic_val);

    // JWT inside Bearer header resolves to a single Jwt finding (more specific)
    let jwt = synth_jwt();
    let bearer_jwt = format!("{}ization: {} {jwt}", "Author", "Bearer");
    let f3 = find_secrets(&bearer_jwt, &opts);
    assert_eq!(f3.len(), 1);
    assert_eq!(f3[0].kind, SecretKind::Jwt);
    assert_eq!(&bearer_jwt[f3[0].start..f3[0].end], jwt);

    // Placeholders ignored
    let bad = [
        "Authorization: Bearer <token>",
        "Authorization: Bearer ********",
        "Authorization: Bearer [secret:auth_header]",
        "Authorization: Basic short",
    ];
    for case in bad {
        assert!(
            find_secrets(case, &opts).is_empty(),
            "should ignore: {case}"
        );
    }
}

#[test]
fn boundary_cases_short_long_alphabet_and_embedded() {
    let opts = high_only();
    let negatives = [
        // AWS: 19 chars (short), 21 chars (long), lowercase, embedded
        format!("{}{}{}", "AK", "IA", gen_upper_alnum(15, 1)),
        format!("{}{}{}", "AK", "IA", gen_upper_alnum(17, 1)),
        format!("{}{}abcdefghijklmnop", "AK", "IA"),
        format!("prefix{}{}{}", "AK", "IA", gen_upper_alnum(16, 1)),
        // GitHub: 35 chars (short), embedded
        format!("ghp_{}", gen_alnum(35, 2)),
        format!("xghp_{}", gen_alnum(36, 2)),
        format!(
            "{}_{}_{}",
            join_parts(&["git", "hub_pat"]),
            gen_alnum(22, 3),
            gen_alnum(58, 4)
        ),
        // GitLab: 19 chars (too short), embedded
        format!("{}{}-{}", "gl", "pat", gen_alnum(19, 5)),
        format!("my{}{}-{}", "gl", "pat", gen_alnum(20, 5)),
        // Slack: 9 chars (too short), no digits
        format!("xoxb-{}", "123456789"),
        format!("xoxb-{}", "abcdefghijklmno"),
        // Stripe: 23 chars (too short)
        format!("sk_live_{}", gen_alnum(23, 11)),
        // Google: 34 chars (short)
        format!("{}{}{}", "AI", "za", gen_b64url(34, 12)),
        // OpenAI: too short, legacy missing watermark
        format!("{}-{}-{}", "sk", "proj", gen_b64url(19, 13)),
        format!("{}-{}", "sk", gen_alnum(48, 14)),
        // Anthropic: too short
        format!("{}-{}-{}", "sk", "ant", gen_alnum(19, 16)),
        // npm: 35 chars (short)
        format!("{}_{}", "npm", gen_alnum(35, 17)),
        // PyPI: 49 chars after prefix
        format!("{}-{}cHlwaS5vcmc{}", "pypi", "AgEI", gen_b64url(49, 18)),
        // SendGrid: too short in part 1 or part 2
        format!("{}.{}.{}", "SG", gen_b64url(21, 19), gen_b64url(43, 20)),
        format!("{}.{}.{}", "SG", gen_b64url(22, 19), gen_b64url(42, 20)),
        // Twilio: 31 hex, 33 hex, non-hex char, all digits
        format!("{}{}", "SK", gen_hex(31, 21)),
        format!("{}{}", "SK", gen_hex(33, 21)),
        format!("{}{}g", "SK", gen_hex(31, 21)),
        format!("{}{}", "SK", "01234567890123456789012345678901"),
        // JWT: header without "alg", 2 parts only, 4 parts
        format!(
            "{}.{}.{}",
            join_parts(&["eyJ", "0eXAiOiJKV1QifQ"]),
            join_parts(&["eyJ", "zdWIiOiIxIn0"]),
            gen_b64url(43, 22)
        ),
        format!(
            "{}.{}",
            join_parts(&["eyJ", "hbGciOiJIUzI1NiJ9"]),
            join_parts(&["eyJ", "zdWIiOiIxIn0"])
        ),
    ];

    for case in &negatives {
        let findings = find_secrets(case, &opts);
        assert!(
            findings.is_empty(),
            "boundary negative case produced findings: {findings:?}"
        );
    }
}

#[test]
fn false_positives_never_reported_as_high() {
    let opts = high_only();
    let benign_samples = [
        // Git commit hashes, SHA-256, MD5
        "commit 4b825dc642cb6eb9a060e54bf8d69288fbee4904",
        "sha256 e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "md5 d41d8cd98f00b204e9800998ecf8427e",
        // UUIDs
        "550e8400-e29b-41d4-a716-446655440000",
        // Base64 image data URL
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
        // Long file paths
        "/home/dev/workspaces/project/crates/core/src/long_module_identifier_name.rs",
        "C:\\Users\\Developer\\AppData\\Local\\Packages\\App\\Settings\\config.json",
        // URLs with token-like path segments but no known prefix
        "https://cdn.example.test/assets/9f8e7d6c5b4a3210fedcba9876543210/bundle.js",
        // Minified JS identifiers
        "function aB1cD2eF3gH4iJ5kL6mN7oP8qR9sT0uV(e){return e.x+e.y}",
        // Bare words and masked passwords
        "Enter your password or token to continue.",
        "Password: ********",
        // Lorem text
        "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor.",
        // Version strings and Windows product-like keys
        "v0.17.1-rc.2+build.20261228",
        "BBBBB-CCCCC-DDDDD-FFFFF-GGGGG",
        // Agent text output lines
        "e12 edit \"Password\" = [redacted] (password) @188,628,760,666",
        "e15 edt \"API secret\" = <redacted> (password, focused) @188,628,760,666",
    ];

    for sample in benign_samples {
        let findings = find_secrets(sample, &opts);
        assert!(
            findings.is_empty(),
            "benign sample triggered High detector: {sample:?} -> {findings:?}"
        );
    }
}

#[test]
fn words_for_finding_maps_exact_touched_words() {
    let text = "key is ghp_placeholder_here done";
    let words = [
        WordSpan { start: 0, end: 3 },   // "key"
        WordSpan { start: 4, end: 6 },   // "is"
        WordSpan { start: 7, end: 11 },  // "ghp_"
        WordSpan { start: 11, end: 27 }, // "placeholder_here"
        WordSpan { start: 28, end: 32 }, // "done"
    ];
    let finding = Finding {
        kind: SecretKind::GithubToken,
        start: 7,
        end: 27,
        confidence: Confidence::High,
    };
    assert_eq!(words_for_finding(&words, &finding), 2..4);
    assert_eq!(text.len(), 32);

    // No overlap
    let miss = Finding {
        kind: SecretKind::GithubToken,
        start: 3,
        end: 4,
        confidence: Confidence::High,
    };
    assert_eq!(words_for_finding(&words, &miss), 0..0);

    // Partial word touch
    let partial = Finding {
        kind: SecretKind::GithubToken,
        start: 5,
        end: 8,
        confidence: Confidence::High,
    };
    assert_eq!(words_for_finding(&words, &partial), 1..3);
}

#[test]
fn public_types_debug_and_display_never_contain_secret_text() {
    let secret = synth_github_classic('p');
    let input = format!("val={secret}");
    let opts = high_only();
    let findings = find_secrets(&input, &opts);
    assert_eq!(findings.len(), 1);
    let f = findings[0];
    let ws = WordSpan {
        start: f.start,
        end: f.end,
    };

    let outputs = [
        format!("{f:?}"),
        format!("{f}"),
        format!("{:?}", f.kind),
        format!("{}", f.kind),
        format!("{:?}", f.confidence),
        format!("{}", f.confidence),
        format!("{opts:?}"),
        format!("{ws:?}"),
    ];
    for rendered in outputs {
        assert!(
            !rendered.contains(&secret),
            "formatted public type leaked secret value"
        );
    }
}

#[test]
fn c1_cluster_union_overlap_never_leaks_remainders() {
    let default_opts = Options::default();
    let all_opts = Options::new().with_personal(true);
    let ghp = synth_github_classic('p');
    let akid = synth_aws_key("AK", "IA");
    let jwt = synth_jwt();

    // Token inside longer assigned value: entire value masked, winner kind is github_token
    let v1 = format!("abc123-{ghp}-tail99");
    let line1 = format!("pass{}={v1}", "word");
    let m1 = find_and_mask(&line1, &default_opts);
    assert_eq!(m1.count, 1);
    assert_eq!(m1.findings[0].kind, SecretKind::GithubToken);
    assert_eq!(m1.findings[0].confidence, Confidence::High);
    assert_eq!(m1.text, "password=[secret:github_token]");

    // Exact match `token=<ghp>` keeps exact token span and github_token kind
    let exact = format!("{}={ghp}", "token");
    let m_exact = find_and_mask(&exact, &default_opts);
    assert_eq!(m_exact.count, 1);
    assert_eq!(m_exact.findings[0].kind, SecretKind::GithubToken);
    assert_eq!(m_exact.text, "token=[secret:github_token]");

    // Token inside Bearer header
    let v2 = format!("abc123.{ghp}.tail99");
    let line2 = format!("{}ization: {} {v2}", "Author", "Bearer");
    let m2 = find_and_mask(&line2, &default_opts);
    assert_eq!(m2.count, 1);
    assert_eq!(m2.findings[0].kind, SecretKind::GithubToken);
    assert_eq!(m2.text, "Authorization: Bearer [secret:github_token]");

    // AWS key id inside URL password
    let v3 = format!("Pa55-{akid}-w0rdTail");
    let line3 = format!("postgres://app:{v3}@db.example.test/x");
    let m3 = find_and_mask(&line3, &default_opts);
    assert_eq!(m3.count, 1);
    assert_eq!(
        m3.text,
        "postgres://app:[secret:aws_access_key_id]@db.example.test/x"
    );

    // JWT inside quoted assigned password value (line-start config form)
    let v4 = format!("abc {jwt} tail9999");
    let line4 = format!("{}=\"{v4}\"", "password");
    let m4 = find_and_mask(&line4, &default_opts);
    assert_eq!(m4.count, 1);
    assert_eq!(m4.findings[0].kind, SecretKind::Jwt);
    assert_eq!(m4.text, "password=\"[secret:jwt]\"");

    // Payment card inside quoted password with personal on
    let card_pwd = format!(
        "{}=\"{} {} {} {} S3cretTail\"",
        "password", "4111", "1111", "1111", "1111"
    );
    let m5 = find_and_mask(&card_pwd, &all_opts);
    assert_eq!(m5.count, 1);
    assert!(!m5.text.contains("S3cretTail"));
    assert!(!m5.text.contains("4111"));
}

#[test]
fn c2_unbounded_values_quoted_unquoted_multibyte_and_bearer() {
    let opts = Options::default();
    let long700 = gen_alnum(700, 61);

    // Unquoted > 512 bytes: full value covered, zero tail left
    let unquoted = format!("api_{}={long700}", "token");
    let m1 = find_and_mask(&unquoted, &opts);
    assert_eq!(m1.count, 1);
    assert_eq!(m1.text, "api_token=[secret:generic_secret]");

    // Quoted > 512 bytes
    let quoted = format!("api_{}=\"{long700}\"", "token");
    let m2 = find_and_mask(&quoted, &opts);
    assert_eq!(m2.count, 1);
    assert_eq!(m2.text, "api_token=\"[secret:generic_secret]\"");

    // Byte 512 landing inside multi-byte character must not drop finding
    let utf8_long = format!("pass{}={}é_tail99", "word", gen_alnum(511, 62));
    let m3 = find_and_mask(&utf8_long, &opts);
    assert_eq!(m3.count, 1);
    assert_eq!(m3.text, "password=[secret:generic_secret]");

    // Bearer token > 4096 bytes
    let bearer4200 = gen_alnum(4200, 63);
    let hdr = format!("{}ization: {} {bearer4200}", "Author", "Bearer");
    let m4 = find_and_mask(&hdr, &opts);
    assert_eq!(m4.count, 1);
    assert_eq!(m4.text, "Authorization: Bearer [secret:auth_header]");
}

#[test]
fn c3_quadratic_regressions_fixed() {
    use std::time::Instant;
    let opts = Options::new().with_personal(true);
    let mib = 1024 * 1024;
    let beg = join_parts(&["-----", "BEGIN PRIVATE KEY", "-----"]);

    let mut pem_armor = String::with_capacity(mib + 64);
    while pem_armor.len() < mib {
        pem_armor.push_str("Version:");
        pem_armor.push_str(&beg);
        pem_armor.push('\n');
    }
    pem_armor.truncate(mib);
    let t0 = Instant::now();
    assert!(find_secrets(&pem_armor, &opts).is_empty());
    let pem_ms = t0.elapsed().as_millis();
    assert!(pem_ms < 1000, "1 MiB PEM armor took {pem_ms} ms");

    let az_pat = format!("account{}={};", "key", "A".repeat(44));
    let mut az_line = String::with_capacity(mib + az_pat.len());
    while az_line.len() < mib {
        az_line.push_str(&az_pat);
    }
    az_line.truncate(mib);
    let t1 = Instant::now();
    // No High findings; Medium may cover unquoted inline value past `;` (still linear).
    assert!(find_secrets(&az_line, &Options::new().with_medium(false)).is_empty());
    let _ = find_secrets(&az_line, &opts);
    let az_ms = t1.elapsed().as_millis();
    assert!(az_ms < 1000, "1 MiB Azure context took {az_ms} ms");
}

#[test]
fn c4_pem_escaped_prefixed_pgp_truncated_and_putty_ppk() {
    let opts = Options::default();
    let b = join_parts(&["-----", "BEGIN PRIVATE KEY", "-----"]);
    let e = join_parts(&["-----", "END PRIVATE KEY", "-----"]);
    let line1 = gen_alnum(64, 70);
    let line2 = gen_alnum(64, 71);
    let line3 = gen_alnum(64, 72);

    // JSON with literal `\n` escapes (GCP service account style)
    let json_pem = format!(
        "{{\"private_{}\": \"{b}\\n{line1}\\n{line2}\\n{line3}\\n{e}\\n\"}}",
        "key"
    );
    let m = find_and_mask(&json_pem, &opts);
    assert_eq!(m.count, 1);
    assert_eq!(m.findings[0].kind, SecretKind::PrivateKey);
    assert!(!m.text.contains(&line1));
    assert!(!m.text.contains(&line2));
    assert!(!m.text.contains(&line3));

    // Line-prefixed and formatted variants (>, pipe, <br>, diff -, string concat, ... noise, unknown header)
    let variants = [
        format!("{b}\n> {line1}\n> {line2}\n> {e}"),
        format!("{b} │\n│ {line1} │\n│ {line2} │\n│ {e}"),
        format!("{b}<br>{line1}<br>{line2}<br>{e}"),
        format!("{b}\n-{line1}\n-{line2}\n-{e}"),
        format!("{b}\\n\" +\n  \"{line1}\\n\" +\n  \"{e}"),
        format!("{b}\n{line1}\n...\n{line2}\n{e}"),
        format!("{b}\nX-Note: custom header\n{line1}\n{line2}\n{e}"),
        format!(
            "{}\nHash: SHA256\n\n{line1}\n{line2}\n{}",
            join_parts(&["-----", "BEGIN PGP PRIVATE KEY BLOCK", "-----"]),
            join_parts(&["-----", "END PGP PRIVATE KEY BLOCK", "-----"])
        ),
    ];
    for (idx, v) in variants.iter().enumerate() {
        let res = find_and_mask(v, &opts);
        assert_eq!(
            res.count, 1,
            "PEM variant #{idx} failed: {:?}",
            res.findings
        );
        assert_eq!(res.findings[0].kind, SecretKind::PrivateKey);
        assert!(!res.text.contains(&line1), "variant #{idx} leaked line1");
        assert!(!res.text.contains(&line2), "variant #{idx} leaked line2");
    }

    // Truncated PEM without END stops before trailing prose
    let trunc = format!("{b}\n{line1}\n{line2}\n\nNext line: hello world");
    let mt = find_and_mask(&trunc, &opts);
    assert_eq!(mt.count, 1);
    assert!(!mt.text.contains(&line1));
    assert!(!mt.text.contains(&line2));
    assert!(mt.text.ends_with("\n\nNext line: hello world"));

    // PuTTY .ppk private key
    let ppk = format!(
        "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\n{}-Lines: 2\n{line1}\n{line2}\nPrivate-MAC: deadbeef",
        "Private"
    );
    let mp = find_and_mask(&ppk, &opts);
    assert_eq!(mp.count, 1);
    assert_eq!(mp.findings[0].kind, SecretKind::PrivateKey);
    assert!(!mp.text.contains(&line1));
    assert!(!mp.text.contains(&line2));
    assert!(mp.text.contains("Private-MAC: deadbeef"));
}

#[test]
fn c5_exact_known_marker_only_never_hides_longer_values() {
    let opts = Options::default();
    let val = format!("Str0ngPassw0rd[sec{}:x]", "ret");
    let line = format!("pass{}={val}", "word");
    let m = find_and_mask(&line, &opts);
    assert_eq!(m.count, 1, "marker suffix must not hide value");
    assert!(!m.text.contains("Str0ngPassw0rd"));

    let unknown_only = format!("pass{}=[sec{}:unknown_kind]", "word", "ret");
    let m2 = find_and_mask(&unknown_only, &opts);
    assert_eq!(m2.count, 1, "unknown marker kind must not count as masked");

    let known_only = "password=[secret:generic_secret]";
    assert!(find_secrets(known_only, &opts).is_empty());
}

#[test]
fn c6_multipart_tokens_and_unique_prefix_tail_coverage() {
    let opts = high_only();

    // GitLab 2-dot routable PAT
    let gl2 = format!(
        "{}{}-{}.01.{}",
        "gl",
        "pat",
        gen_alnum(36, 75),
        gen_alnum(9, 76)
    );
    let m_gl = find_and_mask(&gl2, &opts);
    assert_eq!(m_gl.count, 1);
    assert_eq!(m_gl.findings[0].kind, SecretKind::GitlabToken);
    assert_eq!(m_gl.text, "[secret:gitlab_token]");

    // Slack xoxe.xoxb-... (starts at xoxe.) and xoxe-...
    let xoxe_b = format!(
        "{}.{}b-12345678901-123456789012-{}",
        "xoxe",
        "xox",
        gen_alnum(24, 77)
    );
    let m_sb = find_and_mask(&xoxe_b, &opts);
    assert_eq!(m_sb.count, 1);
    assert_eq!(m_sb.findings[0].kind, SecretKind::SlackToken);
    assert_eq!(m_sb.text, "[secret:slack_token]");

    let xoxe_r = format!("{}-1-{}", "xoxe", gen_alnum(64, 78));
    let m_sr = find_and_mask(&xoxe_r, &opts);
    assert_eq!(m_sr.count, 1);
    assert_eq!(m_sr.findings[0].kind, SecretKind::SlackToken);
    assert_eq!(m_sr.text, "[secret:slack_token]");

    // Unique prefix followed by extra token chars: never leaves a tail
    let ghp = synth_github_classic('p');
    let tailed = format!("{ghp}_extra99");
    let m_t = find_and_mask(&tailed, &opts);
    assert_eq!(m_t.count, 1);
    assert_eq!(m_t.text, "[secret:github_token]");

    let joined = format!("{ghp}{ghp}");
    let m_j = find_and_mask(&joined, &opts);
    assert_eq!(m_j.count, 1);
    assert_eq!(m_j.text, "[secret:github_token]");

    // JWT after dash or underscore
    let jwt = synth_jwt();
    for prefix in ["tok-", "tok_"] {
        let s = format!("{prefix}{jwt}");
        let f = find_secrets(&s, &opts);
        assert_eq!(f.len(), 1, "prefix {prefix}");
        assert_eq!(f[0].kind, SecretKind::Jwt);
        assert_eq!(&s[f[0].start..f[0].end], jwt);
    }
}

#[test]
fn c7_mask_secrets_never_fails_open_on_bad_ranges() {
    let t = "aé🚀 secretvalue123 tail";
    // `a` = 0..1, `é` = 1..3, `🚀` = 3..7, ` ` = 7..8, `secretvalue123` = 8..22
    let mk = |s, e, c| Finding {
        kind: SecretKind::GenericSecret,
        start: s,
        end: e,
        confidence: c,
    };

    // Mid-char start/end widens outward to cover `é`
    assert_eq!(
        mask_secrets(t, &[mk(2, 3, Confidence::High)]),
        "a[secret:generic_secret]🚀 secretvalue123 tail"
    );
    // Out-of-bounds end clamps to text length
    assert_eq!(
        mask_secrets(t, &[mk(0, 999, Confidence::High)]),
        "[secret:generic_secret]"
    );
    // Mid-char start + full value widens outward cleanly
    assert_eq!(
        mask_secrets(t, &[mk(2, 22, Confidence::High)]),
        "a[secret:generic_secret] tail"
    );
    // Hand-made overlapping findings merge to union span (no partial leak!)
    assert_eq!(
        mask_secrets(
            t,
            &[mk(8, 12, Confidence::High), mk(8, 22, Confidence::Medium)]
        ),
        "aé🚀 [secret:generic_secret] tail"
    );
    assert_eq!(
        mask_secrets(
            t,
            &[mk(14, 22, Confidence::High), mk(8, 16, Confidence::High)]
        ),
        "aé🚀 [secret:generic_secret] tail"
    );
    // Inverted / empty / MAX ranges safely skipped without panic
    assert_eq!(mask_secrets(t, &[mk(5, 3, Confidence::High)]), t);
    assert_eq!(
        mask_secrets(t, &[mk(usize::MAX, usize::MAX, Confidence::High)]),
        t
    );
}

#[test]
fn c8_github_stateless_installation_token() {
    let opts = high_only();
    let hdr = join_parts(&["eyJ", "hbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9"]);
    let payload = join_parts(&["eyJ", &gen_b64url(320, 80)]);
    let sig = gen_b64url(120, 81);
    let stateless = format!("{}{}1234567_{hdr}.{payload}.{sig}", "gh", "s_");
    assert!(stateless.len() > 480);

    let m = find_and_mask(&stateless, &opts);
    assert_eq!(m.count, 1);
    assert_eq!(m.findings[0].kind, SecretKind::GithubToken);
    assert_eq!(m.findings[0].confidence, Confidence::High);
    assert_eq!(m.text, "[secret:github_token]");

    // Inside git remote URL and env assignment
    let url = format!("https://x-access-token:{stateless}@github.com/o/r.git");
    let m_url = find_and_mask(&url, &Options::default());
    assert_eq!(m_url.count, 1);
    assert_eq!(m_url.findings[0].kind, SecretKind::GithubToken);
    assert_eq!(
        m_url.text,
        "https://x-access-token:[secret:github_token]@github.com/o/r.git"
    );
}

#[test]
fn c9_openai_anthropic_stripe_slack_webhook_fixes() {
    let opts = high_only();

    // OpenAI leading/trailing `-` and `_`
    let oai1 = format!("{}-{}-_{}", "sk", "proj", gen_b64url(60, 82));
    let oai2 = format!("{}-{}-{}-", "sk", "proj", gen_b64url(60, 83));
    for k in [&oai1, &oai2] {
        let m = find_and_mask(k, &opts);
        assert_eq!(m.count, 1, "OpenAI key missed");
        assert_eq!(m.findings[0].kind, SecretKind::OpenAiApiKey);
        assert_eq!(m.text, "[secret:openai_api_key]");
    }

    // Anthropic containing `--`
    let ant = format!(
        "{}-{}-api03-{}--{}AA",
        "sk",
        "ant",
        gen_alnum(40, 84),
        gen_alnum(51, 85)
    );
    let m_ant = find_and_mask(&ant, &opts);
    assert_eq!(m_ant.count, 1);
    assert_eq!(m_ant.findings[0].kind, SecretKind::AnthropicApiKey);
    assert_eq!(m_ant.text, "[secret:anthropic_api_key]");

    // Stripe 108-char key (`sk_live_` + 100 alnum)
    let stripe108 = format!("{}_{}_{}", "sk", "live", gen_alnum(100, 86));
    let m_st = find_and_mask(&stripe108, &opts);
    assert_eq!(m_st.count, 1);
    assert_eq!(m_st.findings[0].kind, SecretKind::StripeKey);
    assert_eq!(m_st.text, "[secret:stripe_key]");

    // Slack webhooks: `/services/T.../A.../...`, `/workflows/...`, `/triggers/...`
    let hooks = [
        format!(
            "https://hooks.{}.com/services/T{}/A{}/{}",
            "slack",
            gen_upper_alnum(9, 87),
            gen_upper_alnum(9, 88),
            gen_alnum(24, 89)
        ),
        format!(
            "https://hooks.{}.com/workflows/T{}/A{}/1234567890/{}",
            "slack",
            gen_upper_alnum(9, 90),
            gen_upper_alnum(9, 91),
            gen_alnum(24, 92)
        ),
        format!(
            "https://hooks.{}.com/triggers/T{}/7421234567890/{}",
            "slack",
            gen_upper_alnum(9, 93),
            gen_hex(32, 94)
        ),
    ];
    for h in &hooks {
        let m = find_and_mask(h, &opts);
        assert_eq!(m.count, 1, "Slack webhook missed: {h}");
        assert_eq!(m.findings[0].kind, SecretKind::SlackWebhook);
        assert_eq!(m.text, "[secret:slack_webhook]");
    }
}

#[test]
fn c10_aws_base32_and_twilio_medium_rules() {
    let hi = high_only();
    let def = Options::default();

    // AWS key with digit in [2..=7]: High
    let aws_hi = format!("{}{}ABCDEFGHIJ234567", "AK", "IA");
    let f_hi = find_secrets(&aws_hi, &hi);
    assert_eq!(f_hi.len(), 1);
    assert_eq!(f_hi[0].confidence, Confidence::High);

    // AWS key with NO digit (all letters): Medium only, NOT High
    let aws_nodigit = format!("{}{}ABCDEFGHIJKLMNOP", "AS", "IA");
    assert!(find_secrets(&aws_nodigit, &hi).is_empty());
    let f_med = find_secrets(&aws_nodigit, &def);
    assert_eq!(f_med.len(), 1);
    assert_eq!(f_med[0].kind, SecretKind::AwsAccessKeyId);
    assert_eq!(f_med[0].confidence, Confidence::Medium);

    // Non-base32 digits (`0`, `1`, `8`, `9`) rejected completely (e.g. `ASIA2026122900001234`)
    let non_b32 = format!("{}{}2026122900001234", "AS", "IA");
    assert!(find_secrets(&non_b32, &def).is_empty());

    // Twilio SID (`SK` + 32 hex): NOT High, NOT reported without `twilio` on same line
    let sid = synth_twilio();
    assert!(find_secrets(&sid, &hi).is_empty());
    assert!(find_secrets(&format!("PK=USER#1 SK={sid}"), &def).is_empty());

    let twilio_line = format!("twilio api key: {sid}");
    let f_tw = find_secrets(&twilio_line, &def);
    assert_eq!(f_tw.len(), 1);
    assert_eq!(f_tw[0].kind, SecretKind::TwilioApiKey);
    assert_eq!(f_tw[0].confidence, Confidence::Medium);
    assert_eq!(&twilio_line[f_tw[0].start..f_tw[0].end], sid);

    // Twilio auth token (32 hex) assigned to name with `twilio` + (`token` | `secret`)
    let auth_tok = gen_hex(32, 95);
    let tw_tok_line = format!("TWILIO_AUTH_{}={auth_tok}", "TOKEN");
    let f_tok = find_secrets(&tw_tok_line, &def);
    assert_eq!(f_tok.len(), 1);
    assert_eq!(f_tok[0].kind, SecretKind::TwilioAuthToken);
    assert_eq!(f_tok[0].confidence, Confidence::Medium);
    assert_eq!(&tw_tok_line[f_tok[0].start..f_tok[0].end], auth_tok);
}

#[test]
fn c11_new_verified_vendor_formats_and_jwe() {
    let opts = high_only();

    // All 12 GitLab prefixes
    for pfx in [
        "glpat", "gldt", "glrt", "glrtr", "glcbt", "glptt", "gloas", "glft", "glimt", "glagent",
        "glsoat", "glffct",
    ] {
        let tok = format!("{pfx}-{}", gen_alnum(24, 96));
        let m = find_and_mask(&tok, &opts);
        assert_eq!(m.count, 1, "GitLab prefix {pfx} missed");
        assert_eq!(m.findings[0].kind, SecretKind::GitlabToken);
        assert_eq!(m.text, "[secret:gitlab_token]");
    }

    // Amazon Bedrock ABSK
    let bedrock = format!("{}{}{}", "AB", "SK", gen_alnum(120, 97));
    let m_bed = find_and_mask(&bedrock, &opts);
    assert_eq!(m_bed.count, 1);
    assert_eq!(m_bed.findings[0].kind, SecretKind::AwsBedrockApiKey);
    assert_eq!(m_bed.text, "[secret:aws_bedrock_api_key]");

    // Microsoft Entra client secret (`...8Q~...`)
    let entra = format!("{}8{}~{}", gen_alnum(3, 98), "Q", gen_b64url(34, 99));
    let m_en = find_and_mask(&format!("Value {entra}"), &opts);
    assert_eq!(m_en.count, 1);
    assert_eq!(m_en.findings[0].kind, SecretKind::AzureAdClientSecret);
    assert_eq!(m_en.text, "Value [secret:azure_ad_client_secret]");

    // Slack xoxc- and xoxd-
    let xoxc = format!(
        "{}c-12345678901-12345678901-12345678901-{}",
        "xox",
        gen_hex(64, 100)
    );
    let xoxd = format!("{}d-{}%2F{}", "xox", gen_alnum(60, 101), gen_alnum(40, 102));
    for s in [&xoxc, &xoxd] {
        let m = find_and_mask(s, &opts);
        assert_eq!(m.count, 1, "Slack session token missed");
        assert_eq!(m.findings[0].kind, SecretKind::SlackToken);
        assert_eq!(m.text, "[secret:slack_token]");
    }

    // Google GOCSPX- and ya29.
    let gocspx = format!("{}-{}", "GOCSPX", gen_b64url(28, 103));
    let ya29 = format!("{}.{}", "ya29", gen_b64url(100, 104));
    for g in [&gocspx, &ya29] {
        let m = find_and_mask(g, &opts);
        assert_eq!(m.count, 1, "Google OAuth token missed");
        assert_eq!(m.findings[0].kind, SecretKind::GoogleOAuthToken);
        assert_eq!(m.text, "[secret:google_oauth_token]");
    }

    // Stripe whsec_
    let whsec = format!("{}_{}", "whsec", gen_alnum(32, 105));
    let m_wh = find_and_mask(&whsec, &opts);
    assert_eq!(m_wh.count, 1);
    assert_eq!(m_wh.findings[0].kind, SecretKind::StripeKey);
    assert_eq!(m_wh.text, "[secret:stripe_key]");

    // Hugging Face hf_
    let hf = format!("{}_{}", "hf", gen_alnum(34, 106));
    let m_hf = find_and_mask(&hf, &opts);
    assert_eq!(m_hf.count, 1);
    assert_eq!(m_hf.findings[0].kind, SecretKind::HuggingFaceToken);
    assert_eq!(m_hf.text, "[secret:huggingface_token]");

    // 5-part JWE (RFC 7516): {"alg":"RSA-OAEP","enc":"A256GCM"}
    let jwe_hdr = join_parts(&["eyJ", "hbGciOiJSU0EtT0FFUCIsImVuYyI6IkEyNTZHQ00ifQ"]);
    let jwe = format!(
        "{jwe_hdr}.{}.{}.{}.{}",
        gen_b64url(32, 107),
        gen_b64url(16, 108),
        gen_b64url(48, 109),
        gen_b64url(22, 110)
    );
    let m_jwe = find_and_mask(&jwe, &opts);
    assert_eq!(m_jwe.count, 1);
    assert_eq!(m_jwe.findings[0].kind, SecretKind::Jwt);
    assert_eq!(m_jwe.text, "[secret:jwt]");
}

#[test]
fn c12_auth_header_schemes_aws4_escaped_and_standalone_bearer() {
    let hi = high_only();
    let def = Options::default();
    let tok = gen_alnum(28, 111);

    // Multi-scheme Authorization headers
    for scheme in ["Bearer", "Token", "ApiKey", "Api-Key", "Bot"] {
        let hdr = format!("{}ization: {scheme} {tok}", "Author");
        let m = find_and_mask(&hdr, &hi);
        assert_eq!(m.count, 1, "scheme {scheme}");
        assert_eq!(m.findings[0].kind, SecretKind::AuthHeader);
        assert_eq!(
            m.text,
            format!("Authorization: {scheme} [secret:auth_header]")
        );
    }

    // Short Basic base64 (4 chars = "a:b")
    let basic_short = format!("{}ization: {} YTpi", "Author", "Basic");
    let m_bs = find_and_mask(&basic_short, &hi);
    assert_eq!(m_bs.count, 1);
    assert_eq!(m_bs.text, "Authorization: Basic [secret:auth_header]");

    // Raw Authorization value (no scheme word)
    let raw_auth = format!("{}ization: {tok}", "Author");
    let m_raw = find_and_mask(&raw_auth, &hi);
    assert_eq!(m_raw.count, 1);
    assert_eq!(m_raw.text, "Authorization: [secret:auth_header]");

    // Escaped JSON quotes
    let esc_json = format!(
        "{{\\\"{}ization\\\": \\\"{} {tok}\\\"}}",
        "Author", "Bearer"
    );
    let m_esc = find_and_mask(&esc_json, &hi);
    assert_eq!(m_esc.count, 1);
    assert_eq!(m_esc.findings[0].kind, SecretKind::AuthHeader);
    assert!(!m_esc.text.contains(&tok));

    // curl -H "Authorization: Bearer <tok>" does not swallow trailing URL
    let curl = format!(
        "curl -H \"{}ization: {} {tok}\" https://x.test",
        "Author", "Bearer"
    );
    let m_curl = find_and_mask(&curl, &hi);
    assert_eq!(m_curl.count, 1);
    assert_eq!(
        m_curl.text,
        "curl -H \"Authorization: Bearer [secret:auth_header]\" https://x.test"
    );

    // AWS4-HMAC-SHA256 covers Signature= value, NOT algorithm name alone
    let sig64 = gen_hex(64, 112);
    let aws4 = format!(
        "{}ization: AWS4-HMAC-SHA256 Credential=x/20261229/us-east-1/s3/aws4_request, Signature={sig64}",
        "Author"
    );
    let m_aws4 = find_and_mask(&aws4, &hi);
    assert_eq!(m_aws4.count, 1);
    assert!(!m_aws4.text.contains(&sig64));
    assert!(m_aws4.text.contains("AWS4-HMAC-SHA256"));

    // Standalone `Bearer <token>` without Authorization header -> Medium only
    let standalone = format!("{} {tok}", "Bearer");
    assert!(find_secrets(&standalone, &hi).is_empty());
    let m_sb = find_and_mask(&standalone, &def);
    assert_eq!(m_sb.count, 1);
    assert_eq!(m_sb.findings[0].kind, SecretKind::AuthHeader);
    assert_eq!(m_sb.findings[0].confidence, Confidence::Medium);
    assert_eq!(m_sb.text, "Bearer [secret:auth_header]");
}

#[test]
fn c13_azure_json_shared_access_sas_and_aws_sig() {
    let hi = high_only();
    let def = Options::default();

    // JSON `"AccountKey": "<88>"`
    let az88 = synth_azure_key_value();
    let json_ak = format!("{{\"Account{}\": \"{az88}\"}}", "Key");
    let m_ak = find_and_mask(&json_ak, &hi);
    assert_eq!(m_ak.count, 1);
    assert_eq!(m_ak.findings[0].kind, SecretKind::AzureStorageKey);
    assert_eq!(
        m_ak.text,
        "{\"AccountKey\": \"[secret:azure_storage_key]\"}"
    );

    // Azure `SharedAccessKey=`
    let sak = format!("{}=", gen_alnum(43, 113));
    let sb = format!(
        "Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=Root;SharedAccess{}={sak}",
        "Key"
    );
    let m_sak = find_and_mask(&sb, &hi);
    assert_eq!(m_sak.count, 1);
    assert_eq!(m_sak.findings[0].kind, SecretKind::AzureStorageKey);
    assert!(!m_sak.text.contains(&sak));

    // Azure SAS `sig=` with `sv=`/`se=`/`sp=`
    let sas_sig = format!("{}%3D", gen_alnum(40, 114));
    let sas_url = format!(
        "https://demo.blob.core.windows.net/c/f?sv=2024-11-04&se=2027-01-01&sp=r&{}={sas_sig}",
        "sig"
    );
    let m_sas = find_and_mask(&sas_url, &hi);
    assert_eq!(m_sas.count, 1);
    assert_eq!(m_sas.findings[0].kind, SecretKind::AzureStorageKey);
    assert!(!m_sas.text.contains(&sas_sig));

    // AWS X-Amz-Signature= (Medium)
    let amz_sig = gen_hex(64, 115);
    let s3_url = format!(
        "https://b.s3.amazonaws.com/k?X-Amz-Credential=c&X-Amz-{}={amz_sig}",
        "Signature"
    );
    assert!(find_secrets(&s3_url, &hi).is_empty());
    let m_s3 = find_and_mask(&s3_url, &def);
    assert_eq!(m_s3.count, 1);
    assert_eq!(m_s3.findings[0].confidence, Confidence::Medium);
    assert!(!m_s3.text.contains(&amz_sig));

    // AWS_SESSION_TOKEN (long value > 512 bytes)
    let sess = gen_alnum(700, 116);
    let sess_line = format!("AWS_SESSION_{}={sess}", "TOKEN");
    let m_sess = find_and_mask(&sess_line, &def);
    assert_eq!(m_sess.count, 1);
    assert_eq!(m_sess.text, "AWS_SESSION_TOKEN=[secret:generic_secret]");
}

#[test]
fn v2_v3_v4_v5_pem_layouts_whsec_base64_joined_tokens_and_fixed_point() {
    let opts = Options::new();
    let b_hdr = join_parts(&["-----", "BEGIN RSA PRIVATE KEY", "-----"]);
    let e_hdr = join_parts(&["-----", "END RSA PRIVATE KEY", "-----"]);

    let gen_b64 = |len: usize, seed: usize| -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::with_capacity(len);
        for i in 0..len {
            s.push(A[(i * 19 + seed * 7 + 3) % A.len()] as char);
        }
        s
    };

    // V2: all 14 PEM layouts (short tail 10-15, >16 KiB with END, double blank lines,
    // escaped \n, CRLF, space-joined, string-join `"..." +`, indented) have 0 partial leaks.
    let layouts: &[(&str, &str, bool, usize, usize)] = &[
        ("nl end", "\n", true, 1600, 37),
        ("nl noend last10", "\n", false, 1600, 10),
        ("nl noend last15", "\n", false, 1600, 15),
        ("crlf noend last14", "\r\n", false, 1600, 14),
        ("esc noend last14", "\\n", false, 1600, 14),
        ("space noend last14", " ", false, 1600, 14),
        ("big end 40k", "\n", true, 40_000, 14),
        ("big crlf end 40k", "\r\n", true, 40_000, 14),
        ("big esc end 40k", "\\n", true, 40_000, 14),
        ("dblspace noend", "\n\n", false, 1600, 20),
        ("dblspace crlf noend", "\r\n\r\n", false, 1600, 20),
        ("big dblspace end 40k", "\n\n", true, 40_000, 20),
        ("+ join noend", "\" +\n  \"", false, 1600, 14),
        ("indent noend", "\n      ", false, 1600, 14),
    ];

    for (idx, &(name, sep, has_end, total, last_len)) in layouts.iter().enumerate() {
        let mut parts: Vec<String> = (0..total / 64)
            .map(|k| gen_b64(64, idx * 31 + k + 1))
            .collect();
        parts.push(gen_b64(last_len, idx * 31 + 999));
        let body = parts.join(sep);
        let tail = if has_end {
            format!("{sep}{e_hdr}\n")
        } else {
            "\n".to_owned()
        };
        let doc = format!("x\n{b_hdr}{sep}{body}{tail}tail\n");
        let m = find_and_mask(&doc, &opts);
        assert!(m.count >= 1, "[{name}] PEM was missed completely");
        assert_eq!(m.findings[0].kind, SecretKind::PrivateKey, "[{name}]");
        for p in &parts {
            for w in p.as_bytes().windows(8) {
                let ws = std::str::from_utf8(w).unwrap();
                assert!(
                    !m.text.contains(ws),
                    "[{name}] leaked 8-byte window {ws:?} in {:?}",
                    &m.text[..m.text.len().min(120)]
                );
            }
        }
        assert!(
            m.text.ends_with("tail\n"),
            "[{name}] should preserve prose tail: {:?}",
            &m.text[m.text.len().saturating_sub(40)..]
        );
    }

    // V3: Stripe / Standard Webhooks `whsec_` with base64 `+`, `/`, `=`.
    let wh_b64 = format!("wh{}{}+abc/def+123456==", "sec_", gen_b64(26, 42));
    let m_wh = find_and_mask(&format!("signing {wh_b64} done"), &opts);
    assert_eq!(m_wh.count, 1);
    assert_eq!(m_wh.findings[0].kind, SecretKind::StripeKey);
    assert_eq!(m_wh.text, "signing [secret:stripe_key] done");

    // V4: Two joined GitLab routable tokens and two joined SendGrid tokens leave no tail.
    let gl1 = format!("gl{}{}.01.{}", "pat-", gen_alnum(27, 11), gen_alnum(9, 12));
    let gl2 = format!("gl{}{}.01.{}", "pat-", gen_alnum(27, 13), gen_alnum(9, 14));
    let m_gl = find_and_mask(&format!("x {gl1}{gl2} y"), &opts);
    assert_eq!(m_gl.text, "x [secret:gitlab_token] y");

    let sg1 = format!("S{}{}.{}", "G.", gen_alnum(22, 15), gen_alnum(43, 16));
    let sg2 = format!("S{}{}.{}", "G.", gen_alnum(22, 17), gen_alnum(43, 18));
    let m_sg = find_and_mask(&format!("x {sg1}{sg2} y"), &opts);
    assert_eq!(m_sg.text, "x [secret:sendgrid_api_key] y");

    // V5: find_and_mask reaches a fixed point when pass 1 leaves a nested assignment,
    // and performs no second scan when pass 1 finds nothing.
    let ghp = format!("gh{}{}", "p_", gen_alnum(36, 21));
    let nested = format!("pass{}={ghp}tail99", "word");
    let m_nest = find_and_mask(&nested, &opts);
    assert!(m_nest.count >= 1);
    assert!(
        !m_nest.text.contains("tail99"),
        "nested tail leaked: {:?}",
        m_nest.text
    );
    assert_eq!(
        find_and_mask(&m_nest.text, &opts).count,
        0,
        "masked output not idempotent: {:?}",
        m_nest.text
    );

    // V1: Escaped-quote Authorization header with inner escaped quote `\\\"`.
    let a = format!("{}7", gen_alnum(12, 30));
    let b = format!("{}8", gen_alnum(12, 31));
    let auth_esc = format!(
        "{{\\\"Author{}\\\": \\\"Bearer {a}\\\\\\\"{b}\\\"}}",
        "ization"
    );
    let m_ae = find_and_mask(&auth_esc, &opts);
    assert!(
        !m_ae.text.contains(&a),
        "auth esc leaked a: {:?}",
        m_ae.text
    );
    assert!(
        !m_ae.text.contains(&b),
        "auth esc leaked b: {:?}",
        m_ae.text
    );
}

#[test]
fn n1_n2_n3_n5_auth_url_pem_evidence_and_glued_vendor_boundaries() {
    let opts = Options::new();
    let hi = high_only();

    // N1: Authorization false alarms produce 0 findings (High or Medium).
    let auth_negatives = [
        format!(
            "{}: Approved on 12/03/2026 by the finance team",
            "Authorization"
        ),
        format!("{}: See section 4.2 of the handbook", "Authorization"),
        format!("{}: Visa ending in 4242", "Authorization"),
        format!("{}: role-based (admin, editor, viewer)", "Authorization"),
        format!("{}: string | undefined;", "authorization"),
        format!("const {} = await getHeader(req);", "authorization"),
        format!(
            "let {} = new AuthorizationService(config);",
            "authorization"
        ),
        format!("{}: Bearer token is required (RFC 6750)", "Authorization"),
        format!(
            "{}: Bearer tokens expire after 60 minutes.",
            "Authorization"
        ),
        format!("Prior {}: Not required for CPT 99213", "authorization"),
        format!("\"{}\": \"Bearer realm only\",", "authorization"),
        format!(
            "{} = request.headers.get(\"Authorization\")",
            "authorization"
        ),
        format!(
            "pub {}: unsafe extern \"system\" fn(u32) -> i32,",
            "Authorization"
        ),
    ];
    for line in &auth_negatives {
        let f = find_secrets(line, &opts);
        assert!(f.is_empty(), "N1 false alarm on {line:?}: {f:?}");
    }

    // N1: Unknown scheme + 1 token >= 16 chars with digit -> Medium (not High).
    let unk_tok = format!("{}7890", gen_alnum(16, 51));
    let unk_hdr = format!("{}: CustomScheme {unk_tok}", "Authorization");
    assert!(find_secrets(&unk_hdr, &hi).is_empty());
    let f_unk = find_secrets(&unk_hdr, &opts);
    assert_eq!(f_unk.len(), 1);
    assert_eq!(f_unk[0].kind, SecretKind::AuthHeader);
    assert_eq!(f_unk[0].confidence, Confidence::Medium);

    // N2: URL password false alarms (image digests, dev-server /@fs, /@vite, npm /@types) -> 0 High.
    let h64 = gen_hex(64, 52);
    let url_negatives = [
        format!("uses: {}://alpine:3.19@sha256:{h64}", "docker"),
        format!("FROM {}://nginx:1.25.3@sha256:{h64}", "docker"),
        "GET http://localhost:${PORT}/@fs/home/me/app.ts".to_owned(),
        "GET http://localhost:5173/@vite/client 200 in 4 ms".to_owned(),
        "https://www.npmjs.com/package/@types/node".to_owned(),
        "https://maps.example.com/@51.5,-0.12,15z".to_owned(),
    ];
    for line in &url_negatives {
        let f = find_secrets(line, &opts);
        assert!(f.is_empty(), "N2 false alarm on {line:?}: {f:?}");
    }

    // N2 / M2: URL host stops at non-host delimiters (backtick, `\"`, `\n`, `|`, `)`),
    // and non-DB URL followed by an email still finds the URL password.
    let pw = format!("{}9xQ!", gen_alnum(12, 53));
    for line in [
        format!("use `{}://app:{pw}@cache:6379` now", "redis"),
        format!("{{\\\"u\\\":\\\"{}://app:{pw}@cache:6379\\\"}}", "redis"),
        format!("\"{}://app:{pw}@cache:6379\\nX\"", "redis"),
        format!("| {}://app:{pw}@cache|", "redis"),
        format!("[x]({}://app:{pw}@h.example)", "https"),
        format!("'{}://app:{pw}@h.example/x','me@x!'", "https"),
        format!("{}://u:a@{pw}<tail@h/x", "postgres"),
    ] {
        let m = find_and_mask(&line, &opts);
        assert!(
            !m.text.contains(&pw),
            "N2/M2 missed URL pwd in {line:?} -> {:?}",
            m.text
        );
    }

    // N3: Code between PEM marker constants produces 0 findings.
    let b_hdr = join_parts(&["-----", "BEGIN PRIVATE KEY", "-----"]);
    let e_hdr = join_parts(&["-----", "END PRIVATE KEY", "-----"]);
    let pem_code1 = format!(
        "const privateKeyPemHeader = \"{b_hdr}\";\nconst privateKeyPemFooter = \"{e_hdr}\";"
    );
    let pem_code2 = format!(
        "if (!pem.includes(\"{b_hdr}\")) {{\n  throw new InvalidPrivateKeyError(\"bad header\");\n}}\nif (!pem.includes(\"{e_hdr}\")) {{ return; }}"
    );
    assert!(find_secrets(&pem_code1, &opts).is_empty());
    assert!(find_secrets(&pem_code2, &opts).is_empty());

    // N5 / M3: Glued vendor boundaries after `\n`, `\r`, `\t`, `%3D`, `\u003d`, `_`, `KEY_`.
    let ghp = format!("gh{}{}", "p_", gen_alnum(36, 54));
    let aiza = format!("AI{}{}", "za", gen_b64url(35, 55));
    let glpat = format!("gl{}{}", "pat-", gen_b64url(24, 56));
    for tok in [&ghp, &aiza, &glpat] {
        for prefix in ["\\n", "\\r", "\\t", "%3D", "\\u003d", "_", "KEY_"] {
            let s = format!("{prefix}{tok}");
            let m = find_and_mask(&s, &hi);
            assert_eq!(m.count, 1, "N5 missed {tok:?} after {prefix:?}: {s:?}");
            assert!(!m.text.contains(tok.as_str()));
        }
    }
    // Underscore preceded by 20+ base62 chars is NOT a boundary.
    let long_prefix = format!("{}_{ghp}", gen_alnum(22, 57));
    assert!(find_secrets(&long_prefix, &hi).is_empty());
}
