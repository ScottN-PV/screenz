//! Tests for Medium-confidence and Personal (opt-in) secret detectors.
//!
//! All synthetic secret values are built at runtime so no literal in this file
//! matches any detector.

use screenz_core::secrets::{
    Confidence, Finding, Options, SecretKind, WordSpan, find_and_mask, find_secrets, mask_secrets,
    words_for_findings,
};

fn medium_opts() -> Options {
    Options::new()
}

fn personal_opts() -> Options {
    Options::new().with_personal(true)
}

fn personal_only_opts() -> Options {
    Options::new().with_personal(true).with_medium(false)
}

fn synth_value(seed: u8) -> String {
    format!("v{seed}K9mQ2xR7pL4nW")
}

fn synth_github_classic() -> String {
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut out = String::from("gh");
    out.push_str("p_");
    for i in 0..36 {
        out.push(ALPHA[(i * 7 + 5) % ALPHA.len()] as char);
    }
    out
}

fn synth_aws_secret_40() -> String {
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/+";
    let mut out = String::with_capacity(40);
    for i in 0..40 {
        out.push(ALPHA[(i * 11 + 3) % ALPHA.len()] as char);
    }
    out
}

/// Computes a Luhn-valid synthetic card number from a prefix and total length.
fn synth_luhn_card(prefix: &str, total_len: usize) -> String {
    let mut digits: Vec<u8> = prefix.bytes().map(|b| b - b'0').collect();
    let mut counter = 1u8;
    while digits.len() + 1 < total_len {
        digits.push(counter % 10);
        counter = counter.wrapping_add(3);
    }
    // Compute check digit so total mod 10 == 0.
    let mut sum = 0u32;
    let mut double = true; // check digit is rightmost, so next digit left is doubled
    for &d in digits.iter().rev() {
        let mut v = d as u32;
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    let check = ((10 - (sum % 10)) % 10) as u8;
    digits.push(check);
    digits.into_iter().map(|d| (b'0' + d) as char).collect()
}

fn group_card(card: &str, groups: &[usize], sep: char) -> String {
    let mut out = String::new();
    let mut offset = 0;
    for (idx, &g) in groups.iter().enumerate() {
        if idx > 0 {
            out.push(sep);
        }
        out.push_str(&card[offset..offset + g]);
        offset += g;
    }
    out
}

#[test]
fn generic_secret_all_assignment_forms_and_keywords() {
    let opts = medium_opts();
    let val = synth_value(1);

    let forms = [
        format!("pass{}={val}", "word"),
        format!("pass{}: {val}", "wd"),
        format!("db_{}: {val}", "pwd"),
        format!("\"client_{}\": \"{val}\"", "secret"),
        format!("api_{} => \"{val}\"", "key"),
        format!("--{} {val}", "token"),
        format!("--api-{}={val}", "key"),
        format!("export {}={val}", "ACCESS_KEY"),
        format!("set {}={val}", "PRIVATE_KEY"),
        format!("$env:{} = \"{val}\"", "APIKEY"),
        format!("user_{}={val}", "auth"),
        format!("https://api.example.test/v1?api_{}={val}&page=1", "key"),
        format!("e14 edt \"API {}\" = \"{val}\" @100,200,500,240", "token"),
    ];

    for (idx, sample) in forms.iter().enumerate() {
        let findings = find_secrets(sample, &opts);
        assert_eq!(
            findings.len(),
            1,
            "form #{idx} failed ({sample:?}): {findings:?}"
        );
        assert_eq!(findings[0].kind, SecretKind::GenericSecret);
        assert_eq!(findings[0].confidence, Confidence::Medium);
        let matched = &sample[findings[0].start..findings[0].end];
        // URL query values intentionally over-mask to whitespace rather than cutting at `&`.
        if sample.contains("?api_") {
            assert!(
                matched.starts_with(&val),
                "form #{idx} did not cover value ({matched:?})"
            );
        } else {
            assert_eq!(matched, val);
        }

        let masked = mask_secrets(sample, &findings);
        assert!(!masked.contains(&val));
        assert!(
            find_secrets(&masked, &opts).is_empty(),
            "mask not idempotent for form #{idx}: {masked:?}"
        );
    }

    // Disabled when options.medium == false
    let no_med = Options::new().with_medium(false);
    for sample in &forms {
        assert!(find_secrets(sample, &no_med).is_empty());
    }
}

#[test]
fn generic_secret_rejects_short_values_placeholders_paths_urls_and_code() {
    let opts = medium_opts();
    let ignored = [
        // Too short (< 4 chars for password names; < 8 chars for token/key names)
        "password=abc",
        "token: abcdefg",
        // Empty and placeholders
        "password=",
        "password=\"\"",
        "password=********",
        "Password: ********",
        "password=••••••••",
        "password=xxxxxxxx",
        "password=<redacted>",
        "password=[redacted]",
        "password=[secret:generic_secret]",
        "password=${DB_PASSWORD}",
        "password={{secret_value}}",
        "password=%API_KEY%",
        "password=$(fetch_secret)",
        "password=$DB_PASSWORD",
        "password=changeme",
        "password=change_me_now",
        "api_key=your_api_key_here",
        "token=placeholder_value",
        "secret=true",
        "secret=false",
        "secret=null",
        "secret=none",
        // File paths
        "private_key=/etc/ssl/private/server.key",
        "private_key=./config/secrets.pem",
        "token_file=C:\\Users\\dev\\tokens\\auth.json",
        "secret_path=config/secrets.yaml",
        // URL without credentials
        "token_url=https://auth.example.test/oauth2/token",
        "auth_endpoint: https://login.example.test/v2/authorize",
        // Data URL
        "token_icon=data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB",
        // Version string
        "auth_version=v2.14.3-beta.1",
        // Code expressions and non-secret names (`author`, `tokenizer`)
        "password: node.state.password,",
        "token: Option<String>",
        "secret: SecretKind::GenericSecret",
        "password = get_password()",
        "author: \"Jane Developer Smith\"",
        "authority: \"organization_primary_authority\"",
        "tokenizer: \"cl100k_base_encoder\"",
        // UI prose inside quotes
        "\"password\": \"Enter your current password here\"",
        // Agent text redacted password lines
        "e12 edit \"Password\" = [redacted] (password) @188,628,760,666",
        "e15 edt \"API secret\" = <redacted> (password, focused) @188,628,760,666",
        // Authorization header with placeholder
        "\"Authorization\": \"Bearer <token>\"",
        // Bare words without assignment
        "Please rotate your password and token regularly.",
    ];

    for sample in ignored {
        let findings = find_secrets(sample, &opts);
        assert!(
            findings.is_empty(),
            "should NOT match generic_secret: {sample:?} -> {findings:?}"
        );
    }
}

#[test]
fn aws_secret_access_key_requires_aws_secret_name_and_40_base64_chars() {
    let opts = medium_opts();
    let val40 = synth_aws_secret_40();

    // Positive: next to aws_secret name
    let env_line = format!("AWS_{}_ACCESS_KEY={val40}", "SECRET");
    let findings = find_secrets(&env_line, &opts);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, SecretKind::AwsSecretAccessKey);
    assert_eq!(findings[0].confidence, Confidence::Medium);
    assert_eq!(&env_line[findings[0].start..findings[0].end], val40);

    // Negative: bare 40-char base64 without aws_secret name must not match
    assert!(find_secrets(&val40, &opts).is_empty());

    // 39-char value falls back to GenericSecret, not AwsSecretAccessKey
    let short39 = &val40[..39];
    let short_line = format!("aws_{}_access_key={short39}", "secret");
    let short_findings = find_secrets(&short_line, &opts);
    assert_eq!(short_findings.len(), 1);
    assert_eq!(short_findings[0].kind, SecretKind::GenericSecret);
}

#[test]
fn overlap_rule_github_token_inside_token_assignment_produces_one_high_finding() {
    let opts = medium_opts();
    let ghp = synth_github_classic();
    let line = format!("{}={ghp}", "token");
    let findings = find_secrets(&line, &opts);
    assert_eq!(findings.len(), 1, "expected 1 finding, got {findings:?}");
    assert_eq!(findings[0].kind, SecretKind::GithubToken);
    assert_eq!(findings[0].confidence, Confidence::High);
    assert_eq!(&line[findings[0].start..findings[0].end], ghp);
}

#[test]
fn personal_email_address_opt_in_positive_and_negative() {
    let email = format!("alice.dev+1{}example.org", "@");
    let line = format!("Contact <{email}> for access.");

    // Off by default
    assert!(find_secrets(&line, &Options::default()).is_empty());

    // On when options.personal == true (even when medium == false)
    let findings = find_secrets(&line, &personal_only_opts());
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, SecretKind::EmailAddress);
    assert_eq!(&line[findings[0].start..findings[0].end], email);

    let masked = mask_secrets(&line, &findings);
    assert_eq!(masked, "Contact <[secret:email_address]> for access.");
    assert!(find_secrets(&masked, &personal_opts()).is_empty());

    // Negative cases: URL userinfo, numeric TLD, agent text @coords, broken dots
    let negatives = [
        "https://alice@example.org/path",
        "e15 edt \"Name\" @188,628,760,666",
        "9pt@96 dpi",
        "bad..dots@example.org",
        "user@localhost",
        "user@127.0.0.1",
        "user@example.123",
    ];
    for neg in negatives {
        assert!(
            find_secrets(neg, &personal_only_opts()).is_empty(),
            "should not detect email in: {neg:?}"
        );
    }
}

#[test]
fn personal_payment_card_issuers_grouping_and_luhn() {
    let visa16 = synth_luhn_card("4532", 16);
    let visa13 = synth_luhn_card("4111", 13);
    let visa19 = synth_luhn_card("4000", 19);
    let mc_51 = synth_luhn_card("5425", 16);
    let mc_2221 = synth_luhn_card("2221", 16);
    let amex15 = synth_luhn_card("3782", 15);
    let disc16 = synth_luhn_card("6011", 16);
    let jcb16 = synth_luhn_card("3528", 16);
    let diners14 = synth_luhn_card("3056", 14);

    let grouped_cases = [
        visa16.clone(),
        group_card(&visa16, &[4, 4, 4, 4], ' '),
        group_card(&visa16, &[4, 4, 4, 4], '-'),
        visa13,
        group_card(&visa19, &[4, 4, 4, 4, 3], ' '),
        group_card(&mc_51, &[4, 4, 4, 4], ' '),
        group_card(&mc_2221, &[4, 4, 4, 4], '-'),
        group_card(&amex15, &[4, 6, 5], ' '),
        group_card(&disc16, &[4, 4, 4, 4], '-'),
        jcb16,
        group_card(&diners14, &[4, 6, 4], ' '),
    ];

    for card in &grouped_cases {
        // Off by default
        assert!(find_secrets(card, &Options::default()).is_empty());

        let text = format!("Card: {card}.");
        let findings = find_secrets(&text, &personal_only_opts());
        assert_eq!(
            findings.len(),
            1,
            "expected 1 card in {text:?}: {findings:?}"
        );
        assert_eq!(findings[0].kind, SecretKind::PaymentCard);
        assert_eq!(&text[findings[0].start..findings[0].end], card);

        let masked = mask_secrets(&text, &findings);
        assert_eq!(masked, "Card: [secret:payment_card].");
        assert!(find_secrets(&masked, &personal_opts()).is_empty());
    }

    // Invalid Luhn (flip last digit)
    let mut bad_luhn = visa16.clone();
    let last = bad_luhn.pop().unwrap();
    let flipped = if last == '0' { '1' } else { '0' };
    bad_luhn.push(flipped);
    assert!(find_secrets(&bad_luhn, &personal_only_opts()).is_empty());

    // Unknown issuer prefix (starts with 9) even if Luhn-valid
    let unknown_issuer = synth_luhn_card("9123", 16);
    assert!(find_secrets(&unknown_issuer, &personal_only_opts()).is_empty());

    // Wrong length for Amex (16 digits instead of 15)
    let bad_amex_len = synth_luhn_card("3782", 16);
    assert!(find_secrets(&bad_amex_len, &personal_only_opts()).is_empty());

    // Too long (20 contiguous digits) and mixed separators
    let too_long = format!("{visa16}1234");
    assert!(find_secrets(&too_long, &personal_only_opts()).is_empty());
    let mixed_sep = format!(
        "{}-{} {}-{}",
        &visa16[0..4],
        &visa16[4..8],
        &visa16[8..12],
        &visa16[12..16]
    );
    assert!(find_secrets(&mixed_sep, &personal_only_opts()).is_empty());

    // Decimal fraction or trailing decimal must not match
    let dec_before = format!("0.{visa16}");
    let dec_after = format!("{visa16}.5");
    assert!(find_secrets(&dec_before, &personal_only_opts()).is_empty());
    assert!(find_secrets(&dec_after, &personal_only_opts()).is_empty());

    // Two space-separated cards on the same line
    let two_cards = format!(
        "{} {}",
        group_card(&visa16, &[4, 4, 4, 4], ' '),
        group_card(&mc_51, &[4, 4, 4, 4], ' ')
    );
    let two_findings = find_secrets(&two_cards, &personal_only_opts());
    assert_eq!(two_findings.len(), 2, "expected 2 cards: {two_findings:?}");
}

fn assert_no_8byte_window_leaks(masked: &str, secret: &str, label: &str) {
    let b = secret.as_bytes();
    if b.len() < 8 {
        assert!(
            !masked.contains(secret),
            "[{label}] short secret remained in masked output: {masked:?}"
        );
        return;
    }
    for w in b.windows(8) {
        if let Ok(s) = core::str::from_utf8(w) {
            assert!(
                !masked.contains(s),
                "[{label}] 8-byte window {s:?} leaked in masked output: {masked:?}"
            );
        }
    }
}

#[test]
fn c14_c15_c16_normalized_names_line_end_quotes_xml_and_short_passwords() {
    use screenz_core::secrets::find_and_mask;

    let opts = medium_opts();
    let v = synth_value(7);
    let p = format!("Tr0ub4{}&3x", "dor");
    let short_pwd = format!("hun{}2", "ter");
    let aws_sec = synth_aws_secret_40();

    let cases: Vec<(&str, String, String)> = vec![
        // C14: camelCase, expanded keywords, multi-word unquoted labels
        (
            "camel accessKey",
            format!("{{\"access{}\": \"{v}\"}}", "Key"),
            v.clone(),
        ),
        (
            "camel privateKey",
            format!("{{\"private{}\": \"{v}\"}}", "Key"),
            v.clone(),
        ),
        (
            "camel clientSecret",
            format!("{{\"client{}\": \"{v}\"}}", "Secret"),
            v.clone(),
        ),
        ("DB_PASS", format!("DB_{}={p}", "PASS"), p.clone()),
        ("passphrase", format!("SSH_PASS{}={p}", "PHRASE"), p.clone()),
        (
            "credential",
            format!("SERVICE_CRED{}={v}", "ENTIAL"),
            v.clone(),
        ),
        (
            "encryption_key",
            format!("ENCRYPTION_{}={v}", "KEY"),
            v.clone(),
        ),
        ("signing_key", format!("SIGNING_{}={v}", "KEY"), v.clone()),
        ("master_key", format!("MASTER_{}={v}", "KEY"), v.clone()),
        ("app_key", format!("APP_{}={v}", "KEY"), v.clone()),
        (
            "functions_key",
            format!("x-functions-{}: {v}", "key"),
            v.clone(),
        ),
        ("pw colon", format!("{}: {p}", "pw"), p.clone()),
        (
            "multi-word API key",
            format!("API {}: {v}", "key"),
            v.clone(),
        ),
        (
            "multi-word Secret access key",
            format!("Secret access {}: {aws_sec}", "key"),
            aws_sec.clone(),
        ),
        (
            "aws configure prompt",
            format!("AWS Secret Access {} [None]: {aws_sec}", "Key"),
            aws_sec.clone(),
        ),
        // C15: line-start special chars & passphrases, quotes, escaped quotes, XML
        (
            "special semicolon",
            format!("DB_PASS{}=Str0ngPass;w0rdTail", "WORD"),
            "Str0ngPass;w0rdTail".to_string(),
        ),
        (
            "special equals",
            format!("DB_PASS{}=Str0ng{}={}Tail", "WORD", "Pass", "w0rd"),
            format!("Str0ng{}={}Tail", "Pass", "w0rd"),
        ),
        (
            "special hash",
            format!("DB_PASS{}=Str0ngPass#w0rdTail", "WORD"),
            "Str0ngPass#w0rdTail".to_string(),
        ),
        (
            "unquoted passphrase",
            format!("pass{}: Correct horse battery staple 9", "word"),
            "Correct horse battery staple 9".to_string(),
        ),
        (
            "quoted passphrase",
            format!("pass{} = \"correct horse battery staple\"", "word"),
            "correct horse battery staple".to_string(),
        ),
        (
            "yaml doubled quote",
            format!("pass{}: 'Str0ngPa''ssw0rd99'", "word"),
            "Str0ngPa''ssw0rd99".to_string(),
        ),
        (
            "multiline continuation quoted",
            format!("pass{} = \"Str0ngPassw0rd\\\nSecondLine99\"", "word"),
            "Str0ngPassw0rd\\\nSecondLine99".to_string(),
        ),
        (
            "js backtick",
            format!("const api{} = `{v}`;", "Key"),
            v.clone(),
        ),
        (
            "csharp verbatim",
            format!("var pass{} = @\"{p}\";", "word"),
            p.clone(),
        ),
        (
            "python bytes",
            format!("{} = b\"{v}\"", "SECRET"),
            v.clone(),
        ),
        ("python raw", format!("{} = r\"{v}\"", "SECRET"), v.clone()),
        (
            "escaped json",
            format!("body: \"{{\\\"pass{}\\\":\\\"{p}\\\"}}\"", "word"),
            p.clone(),
        ),
        (
            "agent text escaped",
            format!("e7 doc \"x\" = \"api_{} = \\\"{v}\\\"\" @1,2,3,4", "key"),
            v.clone(),
        ),
        (
            "xml element",
            format!("<pass{}>{p}</pass{}>", "word", "word"),
            p.clone(),
        ),
        (
            "xml key/value",
            format!("<add key=\"Api{}\" value=\"{v}\" />", "Secret"),
            v.clone(),
        ),
        (
            "html input",
            format!("<input type=\"pass{}\" value=\"{p}\">", "word"),
            p.clone(),
        ),
        (
            "cmd set quoted",
            format!("set \"DB_PASS{}={p}\"", "WORD"),
            p.clone(),
        ),
        // C16: short passwords 4+ in exact forms
        (
            "short env",
            format!("DB_PASS{}={short_pwd}", "WORD"),
            short_pwd.clone(),
        ),
        (
            "short flag",
            format!("tool --pass{} {short_pwd}", "word"),
            short_pwd.clone(),
        ),
        (
            "short conn str",
            format!("Server=db;Uid=sa;{}={short_pwd};", "Pwd"),
            short_pwd.clone(),
        ),
        (
            "short quoted",
            format!("pass{} = \"{short_pwd}\"", "word"),
            short_pwd.clone(),
        ),
    ];

    for (label, text, secret) in &cases {
        let masked = find_and_mask(text, &opts);
        assert!(
            masked.count >= 1,
            "[{label}] expected >=1 finding in {text:?}, got 0"
        );
        assert_no_8byte_window_leaks(&masked.text, secret, label);
    }

    // C16 negative: token/auth/key values still require 8+ and 2 classes (not all-digits)
    for neg in [
        format!("api_{}=1234567890", "key"),
        format!("{}: 1234567890", "token"),
        format!("{}=abcdefg", "token"),
        format!("pass{}=ab1", "word"),
    ] {
        assert!(
            find_secrets(&neg, &opts).is_empty(),
            "should NOT match: {neg:?}"
        );
    }
}

#[test]
fn c17_c18_c19_c20_labels_commands_urls_placeholders_and_cut_tokens() {
    use screenz_core::secrets::find_and_mask;

    let opts = medium_opts();
    let v = synth_value(9);
    let p = format!("Tr0ub4{}&3x", "dor");
    let aws_sec = synth_aws_secret_40();
    let aws_slash = format!("/{}", &aws_sec[..39]);
    let ghp = synth_github_classic();
    let ghp_cut = format!("{}...", &ghp[..28]);
    let dkr = "docker";

    let cases: Vec<(&str, String, String)> = vec![
        // C17: label then value
        (
            "console next line",
            format!("Secret access {}\n{aws_sec}", "key"),
            aws_sec.clone(),
        ),
        (
            "console tab",
            format!("Secret access {}\t{aws_sec}", "key"),
            aws_sec.clone(),
        ),
        ("password tab", format!("Pass{}\t{p}", "word"), p.clone()),
        (
            "password next line",
            format!("Pass{}\n{p}", "word"),
            p.clone(),
        ),
        (
            "json two lines",
            format!("\"pass{}\":\n  \"{p}\"", "word"),
            p.clone(),
        ),
        (
            "k8s name/value",
            format!("- name: DB_PASS{}\n  value: {p}", "WORD"),
            p.clone(),
        ),
        (
            "agent text 2 rows",
            format!(
                "e5 txt \"Secret access {}\" @1,2,3,4\ne6 txt \"{aws_sec}\" @5,2,3,4",
                "key"
            ),
            aws_sec.clone(),
        ),
        (
            "aws csv",
            format!(
                "Access key ID,Secret access {}\n{}IOSFODNN7ABCDEFG,{aws_sec}",
                "key", "AKIA"
            ),
            aws_sec.clone(),
        ),
        // C18: URL passwords, command forms, typed/index assignments, netrc, cookies
        (
            "url password @ and /",
            format!(
                "postgres://app:p4{}ss/w0rdTail{}db.example.test/x",
                "@", "@"
            ),
            format!("p4{}ss/w0rdTail", "@"),
        ),
        (
            "url password template host",
            format!("postgres://app:p4ssw0rdTail{}${{DB_HOST}}/x", "@"),
            "p4ssw0rdTail".to_string(),
        ),
        (
            "url mongodb multi host",
            format!("mongodb://app:p4ssw0rdTail{}h1:27017,h2:27017/x", "@"),
            "p4ssw0rdTail".to_string(),
        ),
        (
            "url non-ascii user",
            format!("postgres://üser:MySecret99!{}db.example.test/app", "@"),
            "MySecret99!".to_string(),
        ),
        (
            "url all-digit redis",
            format!("redis://:9876543210{}cache.example.test:6379/0", "@"),
            "9876543210".to_string(),
        ),
        (
            "curl -u",
            format!("curl -u admin:{p} https://api.example.test"),
            p.clone(),
        ),
        (
            "curl --user",
            format!("curl --user admin:{p} https://api.example.test"),
            p.clone(),
        ),
        (
            "docker login -p",
            format!("{dkr} login -u bob -p {p}"),
            p.clone(),
        ),
        (
            "sshpass -p",
            format!("sshpass -p '{p}' ssh bob@h"),
            p.clone(),
        ),
        (
            "powershell -Password",
            format!("Connect-X -Pass{} \"{p}\"", "word"),
            p.clone(),
        ),
        (
            "powershell -ApiKey",
            format!("nuget push x.nupkg -Api{} {v}", "Key"),
            v.clone(),
        ),
        (
            "powershell SecureString",
            format!("ConvertTo-SecureString \"{p}\" -AsPlainText -Force"),
            p.clone(),
        ),
        (
            "rust typed assign",
            format!("const API_{}: &str = \"{v}\";", "TOKEN"),
            v.clone(),
        ),
        (
            "ts typed assign",
            format!("const pass{}: string = \"{p}\";", "word"),
            p.clone(),
        ),
        (
            "index assign",
            format!("cfg['pass{}'] = '{p}'", "word"),
            p.clone(),
        ),
        (
            "netrc",
            format!("machine h login bob pass{} {p}", "word"),
            p.clone(),
        ),
        (
            "http Cookie",
            format!("Cookie: sessionid={v}{v}"),
            format!("{v}{v}"),
        ),
        (
            "http Set-Cookie",
            format!("Set-Cookie: JSESSIONID={v}{v}; Path=/"),
            format!("{v}{v}"),
        ),
        // C19: placeholder & code rule fixes
        (
            "dollar password",
            format!("pass{}='$uperSecret99'", "word"),
            "$uperSecret99".to_string(),
        ),
        (
            "dollar url password",
            format!("postgres://app:$uperSecret99{}db.test/x", "@"),
            "$uperSecret99".to_string(),
        ),
        (
            "aws secret starts /",
            format!("AWS_{}_ACCESS_KEY={aws_slash}", "SECRET"),
            aws_slash.clone(),
        ),
        (
            "value with ..",
            format!("pass{}=Str0ng..Passw0rd", "word"),
            "Str0ng..Passw0rd".to_string(),
        ),
        (
            "value with (",
            format!("pass{}=Str0ng(Passw0rd", "word"),
            "Str0ng(Passw0rd".to_string(),
        ),
        (
            "value with [",
            format!("pass{}=Str0ng[Passw0rd", "word"),
            "Str0ng[Passw0rd".to_string(),
        ),
        (
            "value with ::",
            format!("pass{}=Str0ng::Passw0rd", "word"),
            "Str0ng::Passw0rd".to_string(),
        ),
        (
            "value starts &",
            format!("pass{}=&Str0ngPassw0rd", "word"),
            "&Str0ngPassw0rd".to_string(),
        ),
        (
            "value starts /",
            format!("pass{}=/Str0ngPassw0rd", "word"),
            "/Str0ngPassw0rd".to_string(),
        ),
        (
            "value starts [a1]",
            format!("pass{}=[a1]Str0ngPassw0rd", "word"),
            "[a1]Str0ngPassw0rd".to_string(),
        ),
        (
            "value starts {{a1}}",
            format!("pass{}={{a1}}Str0ngPassw0rd", "word"),
            "{a1}Str0ngPassw0rd".to_string(),
        ),
        // C20: cut tokens with ... or …
        ("cut ghp bare", ghp_cut.clone(), ghp[..28].to_string()),
        (
            "cut ghp in assign",
            format!("{} = {ghp_cut}", "token"),
            ghp[..28].to_string(),
        ),
        (
            "cut ghp unicode ellipsis",
            format!("{}…", &ghp[..28]),
            ghp[..28].to_string(),
        ),
    ];

    for (label, text, secret) in &cases {
        let masked = find_and_mask(text, &opts);
        assert!(
            masked.count >= 1,
            "[{label}] expected >=1 finding in {text:?}, got 0"
        );
        assert_no_8byte_window_leaks(&masked.text, secret, label);
    }

    // C18 negative: `http://host:8080@backup` must NOT match UrlPassword
    assert!(
        find_secrets("http://host:8080@backup", &opts).is_empty(),
        "host:port@ must not match UrlPassword"
    );
}

#[test]
fn c21_false_alarms_zero_high_and_minimal_medium() {
    let high_only = Options::new().with_medium(false);
    let default_opts = Options::default();

    // Joined at run time: the source must hold no text in the form of a real access key.
    let sort_key_line = ["PK=USER#1042 SK=S", "K550e8400e29b41d4a716446655440000"].concat();
    let cache_key_line = ["cache_key=S", "Kd41d8cd98f00b204e9800998ecf8427e"].concat();
    let lines: &[&str] = &[
        // Code, types, member reads, config, CSS, i18n, UI, logs, agent text
        "let token = lexer.next_token();",
        "let token = currentToken;",
        "const accessToken = response.accessToken;",
        "this.password = userPassword;",
        "password = req.body.Password",
        "    public async Task RunAsync(string id, CancellationToken token = defaultToken)",
        "token: CancellationToken,",
        "password: SecretString,",
        "    secret: SecretStr = None",
        "private readonly tokenService: TokenService;",
        "constructor(private authService: AuthenticationService) {}",
        "authorization: AuthorizationHandler,",
        "def login(username: str, password: Optional[str] = None):",
        "if (token.kind == TokenKind.Identifier) {",
        "Token::Identifier => self.parse_identifier(),",
        "case TokenType.StringLiteral: return parseString();",
        "tokenBuffer = new StringBuilder();",
        "let auth = useAuthContext();",
        "const [password, setPassword] = useState(\"\");",
        "<input type=\"password\" name=\"password\" autocomplete=\"current-password\">",
        "<label for=\"password\">Password</label>",
        "token_type: \"access_token\",",
        "\"token_type\": \"bearer_token\",",
        "\"tokenType\": \"AuthorizationCode\"",
        "\"grant_type\": \"authorization_code\"",
        "max_tokens: 100000000,",
        "max_tokens = 4096",
        "total_tokens: 12345678",
        "\"tokenizer_class\": \"LlamaTokenizerFast\"",
        "\"eos_token\": \"<|endoftext|>\"",
        "\"pad_token\": \"[PAD_TOKEN]\"",
        "\"bos_token\": \"<s>\"",
        "tokens: Vec<TokenStream>,",
        ".password-input { width: 100%; }",
        "  --token-color-primary: rebeccapurple;",
        "  --color-token-keyword: #d73a49ff;",
        "input[type=password]:focus { outline-offset: 2px }",
        "passwordErrorMessage = \"Password-is-too-short\"",
        "\"passwordLabel\": \"Kennwort-Wiederholung\"",
        "\"forgot_password\": \"Forgot password?\"",
        "\"password\": \"Contraseña nueva\"",
        "\"reset_password\": \"Passwort zurücksetzen\"",
        "auth_provider: google-oauth2",
        "auth_method = client_secret_basic",
        "authMethod: \"scram-sha-256\"",
        "secretName: my-app-tls-secret",
        "secret_name: prod/database/main",
        "    secretKeyRef:",
        "imagePullSecrets: registry-credentials",
        "existingSecret: postgres-credentials",
        "tokenSecretName: \"my-service-token\"",
        "serviceAccountToken: projected-volume",
        "secret_id = google_secret_manager_secret.db.id",
        "password = var.db_password",
        "password = var.database1_password",
        "password = random_password.db.result",
        "password: process.env.DB_PASSWORD,",
        r#"password = os.environ["DB_PASSWORD"]"#,
        "password: config.dbPassword,",
        "PasswordAuthentication: disabled-by-policy",
        "AuthorizedKeysFile: .ssh/authorized_keys",
        "auth: required-for-writes",
        "api_key_header = \"X-API-Key-Header\"",
        "apiKeyHeaderName: \"X-Custom-Key\"",
        "TOKEN_ENDPOINT_AUTH=client_secret_post",
        "CSRF_TOKEN_NAME = \"csrfmiddlewaretoken\"",
        "xsrfCookieName: 'XSRF-TOKEN'",
        "access_key_id: number;",
        "Author: Jane Developer",
        "Co-Authored-By: Jane Developer",
        "author_auth: Jane-Developer",
        "authors = [\"Screenz contributors\"]",
        "const DEFAULT_TOKEN_HEADER: &str = \"X-Request-Id\";",
        "password_hash_algo: \"argon2id\",",
        "TokenType::RefreshToken => \"refresh_token\",",
        "let auth_scheme = \"oauth2_pkce\";",
        "let token = \"IDENTIFIER\";",
        "token = \"LPAREN_DELIMITER\";",
        "export const AUTH_PROVIDER = \"google-workspace\";",
        "const passwordField = \"current-password\";",
        "<input type=\"password\" autocomplete=\"new-password\" name=\"password\" />",
        "def login(username, password=\"\"):",
        "api_key_header = \"X-API-Key\"",
        "auth_backend = \"django.contrib.auth.backends.ModelBackend\"",
        "AccessToken string `json:\"access_token\"`",
        "[JsonProperty(\"client_secret\")] public string ClientSecret { get; set; }",
        "SELECT user_id, password_updated_at, auth_method FROM users;",
        "TOKEN_REGEX = r\"[A-Za-z_][A-Za-z0-9_]*\"",
        "const tokenKind = \"StringLiteral\";",
        "// Parses Authorization: Bearer <token> from HTTP/1.1 headers",
        "SecretKind::GithubToken => \"github_token\",",
        "{\"password\": {\"type\": \"string\", \"minLength\": 12}}",
        "--token-color-primary: #2563eb;",
        "ORDER_REF=ASIA2026122900001234",
        sort_key_line.as_str(),
        cache_key_line.as_str(),
        "AKIAIOSFODNN7EXAMPLE",
        "http://host:8080@backup",
        "WARN password: verification-failed for user bob",
        "INFO token: refreshed-successfully",
        "secret: created-successfully",
        "2026-12-28T18:04:11Z INFO auth: session-refreshed user=42",
        "Password: Required field",
        "Password: (unchanged)",
        "Password: At least 12 characters",
        "Password: Expires in 30 days",
        "Password: Forgotten?",
        "New password: Re-enter password:",
        "Secret: Click to reveal",
        "API key: Generate new key",
        "API key: Generate",
        "Access key: Last used 3 days ago",
        "Private key: Installed on this device",
        "Authentication: Two-factor",
        "Auth: Username and password",
        "Token: Expired yesterday",
        "Password policy: Minimum 12 characters",
        "Password strength: Excellent",
        "Password hint: grandmother",
        "Secret santa: Christopher",
        "Bob: did you see the password: yesterday it stopped working",
        "Bob: the token: basically it expires",
        "Password manager: Bitwarden",
        "Password last changed: Wednesday",
        "Token expiry: 2026-12-31T00:00:00Z",
        "Token created: 2026-12-31",
        "Token name: deploy-production",
        "Secret type: Kubernetes",
        "\"password\": \"Password\",",
        "\"password_hint\": \"Must be at least 12 characters\",",
        "\"api_token\": \"Personal Access Token\",",
        "\"password\": \"Mot de passe\",",
        "password_policy: \"minimum_12_chars_mixed\"",
        "password_max_age_days = 90",
        "token_issuer: \"https://auth.example.test/\"",
        "token_algorithm = \"RS256\"",
        "secret_name: \"prod/billing/db-credentials\"",
        "secret_arn = \"arn:aws:secretsmanager:us-east-1:123456789012:secret:app-db\"",
        "api_key_env: \"OPENAI_API_KEY\"",
        "AuthPackages = \"kerberos,msv1_0,schannel\"",
        "e12 edt \"Password\" = <redacted> (password) @188,628,760,666",
        "e13 txt \"Password: 12 characters or more\" @1,2,3,4",
        "e14 cmb \"Token type\" = \"Personal access token\" (collapsed) @1,2,3,4",
        "e15 edt \"Token name\" = \"deploy-production\" @1,2,3,4",
        "e16 cmb \"Authentication\" = \"Windows Authentication\" @1,2,3,4",
        "e17 edt \"Secret name\" = \"projects/demo\" @1,2,3,4",
        "e18 chk [x] \"Show password\" @1,2,3,4",
        "e19 cmb \"Password expires\" = \"Never expires\" @1,2,3,4",
        "e20 hdr \"Authorization\" @1,2,3,4",
        "e21 cmb \"Auth mode\" = \"Certificate\" @1,2,3,4",
        "e22 lnk \"Reset password\" = \"https://example.test/reset\" @1,2,3,4",
        "e23 cell \"Access key age\" = \"125 days\" @1,2,3,4",
        "e18 cmb \"Auth method\" = \"SSO (SAML 2.0)\" (collapsed) @188,502,520,540",
        "e19 edt \"Token name\" = \"CI deploy key\" @188,566,760,604",
    ];

    let mut med_hits = Vec::new();
    for line in lines {
        let fh = find_secrets(line, &high_only);
        assert!(fh.is_empty(), "High FP on normal line: {line:?} -> {fh:?}");
        let fd = find_secrets(line, &default_opts);
        if !fd.is_empty() {
            med_hits.push((*line, fd));
        }
    }
    assert!(
        med_hits.is_empty(),
        "Unexpected Medium FPs ({}): {med_hits:#?}",
        med_hits.len()
    );

    // Tab-separated UI prompt line built with a real tab
    let pwd_lbl = "Password:";
    let tab_ui = format!("{pwd_lbl}\tConfirm password:");
    assert!(find_secrets(&tab_ui, &default_opts).is_empty());

    // C10 explicitly mandates keeping letter-only `[A-Z2-7]{16}` AWS key IDs as Medium
    // (~3.6% of real AWS key IDs have no digits), so `REGION_CODE=ASIA...` is 0 High and 1 Medium.
    let asia_letters = format!("REGION_CODE={}PACIFICREGIONONE", "ASIA");
    assert!(find_secrets(&asia_letters, &high_only).is_empty());
    let asia_med = find_secrets(&asia_letters, &default_opts);
    assert_eq!(asia_med.len(), 1);
    assert_eq!(asia_med[0].kind, SecretKind::AwsAccessKeyId);
    assert_eq!(asia_med[0].confidence, Confidence::Medium);
}

#[test]
fn c22_personal_email_extensions_ssh_and_card_colon_nbsp() {
    let personal = personal_only_opts();
    let all = personal_opts();

    // Reject file extensions, version strings, and git@host: SSH forms
    for neg in [
        "icon@2x.png",
        "react@18.2.0.tgz",
        "bundle@1.0.js",
        "To git@github.com:org/repo.git",
        "scp deploy@prod.example.org:/var/www/app",
        "npm warn deprecated request@2.88.2: request has been deprecated",
        "12:4111111111111111",
    ] {
        assert!(
            find_secrets(neg, &personal).is_empty(),
            "personal should NOT match {neg:?}"
        );
    }

    // Valid email followed by colon + space still matches
    let email = format!("alice{}example.org", "@");
    let email_colon = format!("{email}: please check");
    let ef = find_secrets(&email_colon, &personal);
    assert_eq!(ef.len(), 1);
    assert_eq!(ef[0].kind, SecretKind::EmailAddress);
    assert_eq!(&email_colon[ef[0].start..ef[0].end], email);

    // Card after `:` when char before `:` is not a digit
    let visa16 = synth_luhn_card("4111", 16);
    let json_pan = format!("{{\"pan\":{visa16}}}");
    let jf = find_secrets(&json_pan, &personal);
    assert_eq!(jf.len(), 1, "json pan missed: {jf:?}");
    assert_eq!(jf[0].kind, SecretKind::PaymentCard);
    assert_eq!(&json_pan[jf[0].start..jf[0].end], visa16);

    let card_colon = format!("card:{}", group_card(&visa16, &[4, 4, 4, 4], ' '));
    let cf = find_secrets(&card_colon, &personal);
    assert_eq!(cf.len(), 1, "card: missed: {cf:?}");
    assert_eq!(cf[0].kind, SecretKind::PaymentCard);

    // No-break space (U+00A0) as group separator
    let nbsp_card = format!("card {}", group_card(&visa16, &[4, 4, 4, 4], '\u{00A0}'));
    let nf = find_secrets(&nbsp_card, &personal);
    assert_eq!(nf.len(), 1, "nbsp card missed: {nf:?}");
    assert_eq!(nf[0].kind, SecretKind::PaymentCard);

    // Non-digit boundary on both sides
    let extra_digit = format!("9{visa16}");
    let trailing_digit = format!("{visa16}9");
    assert!(find_secrets(&extra_digit, &personal).is_empty());
    assert!(find_secrets(&trailing_digit, &personal).is_empty());

    // Email or card embedded in a password value: cluster union masks the full password
    let pwd_email = format!("pass{}=bob{}example.org-S3cretTail", "word", "@");
    let me = find_and_mask(&pwd_email, &all);
    assert_eq!(me.count, 1);
    assert!(!me.text.contains("S3cretTail"));

    let pwd_card = format!(
        "pass{}=\"{} S3cretTail\"",
        "word",
        group_card(&visa16, &[4, 4, 4, 4], ' ')
    );
    let mc = find_and_mask(&pwd_card, &all);
    assert_eq!(mc.count, 1);
    assert!(!mc.text.contains("S3cretTail"));
}

#[test]
fn c23_api_kinds_from_str_is_identifier_options_and_words_for_findings() {
    use core::str::FromStr;

    // Options builder and Confidence ordering (Medium < High)
    let def = Options::new();
    assert!(!def.personal);
    assert!(def.medium);
    assert_eq!(def, Options::default());
    let custom = Options::new().with_personal(true).with_medium(false);
    assert!(custom.personal);
    assert!(!custom.medium);
    assert!(Confidence::Medium < Confidence::High);

    // Fixed complete table of all 27 stable SecretKind names and is_identifier flags
    let expected: &[(&str, SecretKind, bool)] = &[
        ("aws_access_key_id", SecretKind::AwsAccessKeyId, true),
        (
            "aws_secret_access_key",
            SecretKind::AwsSecretAccessKey,
            false,
        ),
        ("aws_bedrock_api_key", SecretKind::AwsBedrockApiKey, false),
        (
            "azure_ad_client_secret",
            SecretKind::AzureAdClientSecret,
            false,
        ),
        ("github_token", SecretKind::GithubToken, false),
        ("gitlab_token", SecretKind::GitlabToken, false),
        ("slack_token", SecretKind::SlackToken, false),
        ("slack_webhook", SecretKind::SlackWebhook, false),
        ("stripe_key", SecretKind::StripeKey, false),
        ("google_api_key", SecretKind::GoogleApiKey, false),
        ("google_oauth_token", SecretKind::GoogleOAuthToken, false),
        ("openai_api_key", SecretKind::OpenAiApiKey, false),
        ("anthropic_api_key", SecretKind::AnthropicApiKey, false),
        ("huggingface_token", SecretKind::HuggingFaceToken, false),
        ("npm_token", SecretKind::NpmToken, false),
        ("pypi_token", SecretKind::PypiToken, false),
        ("sendgrid_api_key", SecretKind::SendGridApiKey, false),
        ("twilio_api_key", SecretKind::TwilioApiKey, true),
        ("twilio_auth_token", SecretKind::TwilioAuthToken, false),
        ("jwt", SecretKind::Jwt, false),
        ("private_key", SecretKind::PrivateKey, false),
        ("azure_storage_key", SecretKind::AzureStorageKey, false),
        ("url_password", SecretKind::UrlPassword, false),
        ("auth_header", SecretKind::AuthHeader, false),
        ("generic_secret", SecretKind::GenericSecret, false),
        ("email_address", SecretKind::EmailAddress, false),
        ("payment_card", SecretKind::PaymentCard, false),
    ];

    assert_eq!(SecretKind::ALL.len(), expected.len());
    for (&actual_kind, &(name, exp_kind, exp_is_id)) in SecretKind::ALL.iter().zip(expected.iter())
    {
        assert_eq!(actual_kind, exp_kind);
        assert_eq!(actual_kind.as_str(), name);
        assert_eq!(actual_kind.to_string(), name);
        assert_eq!(SecretKind::from_str(name), Ok(exp_kind));
        assert_eq!(actual_kind.is_identifier(), exp_is_id);
    }
    assert!(SecretKind::from_str("nonexistent_kind").is_err());

    // words_for_findings merges adjacent/overlapping word ranges and reports uncovered findings
    let words = [
        WordSpan { start: 0, end: 5 },
        WordSpan { start: 6, end: 12 },
        WordSpan { start: 13, end: 18 },
        WordSpan { start: 30, end: 40 },
        WordSpan { start: 41, end: 49 },
        WordSpan { start: 50, end: 60 },
    ];
    let findings = [
        Finding {
            kind: SecretKind::GenericSecret,
            start: 6,
            end: 12,
            confidence: Confidence::Medium,
        },
        Finding {
            kind: SecretKind::GithubToken,
            start: 13,
            end: 18,
            confidence: Confidence::High,
        },
        Finding {
            kind: SecretKind::Jwt,
            start: 20,
            end: 28, // sits in the gap 18..30 -> touches NO word -> NOT covered!
            confidence: Confidence::High,
        },
        Finding {
            kind: SecretKind::StripeKey,
            start: 52,
            end: 58,
            confidence: Confidence::High,
        },
    ];
    let mapped = words_for_findings(&words, &findings);
    // Ranges 1..2 and 2..3 merge into 1..3; range 5..6 stays separate.
    assert_eq!(mapped.word_ranges, vec![1..3, 5..6]);
    assert_eq!(mapped.uncovered_findings, vec![2]);
}

#[test]
fn v1_quoting_escapes_csv_line_start_and_inline_symbol_forms() {
    let opts = Options::new();
    let a = format!("{}7a", "AbCdEfGhIj12");
    let b = format!("{}8b", "MnOpQrStUv34");

    let cases: Vec<(&str, String)> = vec![
        (
            "sh '\\''",
            format!("export DB_PASS{}='{a}'\\''{b}'\n", "WORD"),
        ),
        ("sh '\"'\"'", format!("DB_PASS{}='{a}'\"'\"'{b}'\n", "WORD")),
        (
            "ps backtick",
            format!("$env:DB_PASS{} = \"{a}`\"{b}\"\r\n", "WORD"),
        ),
        (
            "json2 esc",
            format!("{{\\\"pass{}\\\": \\\"{a}\\\\\\\"{b}\\\"}}", "word"),
        ),
        (
            "json esc",
            format!("{{\"{}{}\": \"{a}\\\"{b}\"}}", "pa", "ssword"),
        ),
        (
            "agent row esc",
            format!("e2 edit \"{}{}\" = \"{a}\\\"{b}\" @1,2,3,4", "Pa", "ssword"),
        ),
        (
            "agent 2row esc",
            format!(
                "e1 txt \"Pass{}\" @1,2,3,4\ne2 txt \"{a}\\\"{b}\" @1,2,3,4\n",
                "word"
            ),
        ),
        (
            "agent 2row = esc",
            format!(
                "e1 txt \"API {}\" @1,2,3,4\ne2 edit \"\" = \"{a}\\\"{b}\" @1,2,3,4\n",
                "key"
            ),
        ),
        ("vb dbl", format!("pass{} = \"{a}\"\"{b}\"\n", "word")),
        (
            "csv dbl",
            format!("aws_access_key_id,pass{}\nx,\"{a}\"\"{b}\"\n", "word"),
        ),
        (
            "csv comma",
            format!("user,pass{}\nbob,\"{a},{b}\"\n", "word"),
        ),
        ("space env", format!("DB_PASS{}={a} {b}\n", "WORD")),
        ("space ;kv", format!("DB_PASS{}={a} x;ab={b}\n", "WORD")),
        ("env ;kv", format!("DB_PASS{}={a};ab={b}\n", "WORD")),
        ("wrap cont", format!("DB_PASS{}={a}\\\n{b}\n", "WORD")),
        ("set q", format!("set \"DB_PASS{}={a}&{b}\"\r\n", "WORD")),
        (
            "curl sq esc",
            format!("{} -u 'bob:{a}'\\''{b}' https://h.example\n", "curl"),
        ),
        ("diff +", format!("+DB_PASS{}={a};{b}\n", "WORD")),
        ("diff -", format!("-  pass{}: {a},{b}\n", "word")),
        ("quote >", format!("> DB_PASS{}={a}){b}\n", "WORD")),
        ("pipe |", format!("| DB_PASS{}={a}]{b}\n", "WORD")),
        ("lineno", format!("12  DB_PASS{}={a}}}{b}\n", "WORD")),
        (
            "compose q",
            format!("    - \"DB_PASS{}={a},{b}\"\n", "WORD"),
        ),
        (
            "docker -e",
            format!("docker run -e DB_PASS{}={a},{b} img\n", "WORD"),
        ),
        (
            "docker -e q",
            format!("docker run -e \"DB_PASS{}={a},{b}\" img\n", "WORD"),
        ),
        ("dockerfile ENV", format!("ENV DB_PASS{}={a};{b}\n", "WORD")),
        (
            "agent row env",
            format!(
                "e12 edit \"Body\" = \"DB_PASS{}={a},{b}\" @1,2,3,4\n",
                "WORD"
            ),
        ),
        (
            "cli --password",
            format!("tool --pass{} {a},{b};{a} --x\n", "word"),
        ),
        (
            "conn str",
            format!("Server=h;User ID=a;Pass{}={a};{b};Encrypt=True\n", "word"),
        ),
        (
            "triple quote",
            format!("pass{} = \"\"\"{a},{b}\"\"\"\n", "word"),
        ),
        ("paren sp", format!("DB_PASS{}=({a}) {b}\n", "WORD")),
    ];

    for (name, input) in &cases {
        let m = find_and_mask(input, &opts);
        assert!(m.count >= 1, "[{name}] missed completely: {input:?}");
        assert!(
            !m.text.contains(&a) && !m.text.contains(&b),
            "[{name}] partial leak: {input:?} -> {:?}",
            m.text
        );
        assert_eq!(
            find_and_mask(&m.text, &opts).count,
            0,
            "[{name}] not idempotent: {:?}",
            m.text
        );
    }

    // All inline special characters must NOT cut an unquoted inline value.
    for sep in [
        ',', ';', ')', ']', '}', '<', '>', '=', '\'', '`', '%', '!', '#', '@',
    ] {
        let sample = format!("tool --pass{} {a}{sep}{b} --x\n", "word");
        let m = find_and_mask(&sample, &opts);
        assert!(
            !m.text.contains(&a) && !m.text.contains(&b),
            "inline cut at {sep:?}: {sample:?} -> {:?}",
            m.text
        );
    }
}

#[test]
fn n4_weak_standalone_names_i18n_sentences_and_counters() {
    let opts = Options::new();

    // Stand-alone weak names, counters, code pointers/indexing, and JSON i18n sentences -> 0 findings.
    let negatives = [
        "Pass: 128, Fail: 3, Skip: 12",
        "pass: 53 tests in 1.24s",
        "Tests pass: 1204/1204",
        "First pass: 3 warnings",
        "Boarding pass: Gate B22 seat 14C",
        "e17 txt \"Session\" = \"Session 4 of 12\" @1,2,3,4",
        "Session: 2nd floor, Hall 3",
        "Session: Tuesday 14:00-15:30, Room B12",
        "Signature: John A. Smith, 12 March 2026",
        "Signature: fn(&str, usize) -> Option<u32>",
        "sig: *const u8,",
        "sig: Vec<u8>,",
        "password: *const ::std::os::raw::c_char,",
        "let token = tokens[idx + 1];",
        "let token = self.tokens[self.pos + 1];",
        "password: { type: String, required: true, minlength: 8 },",
        "\"password\": \"Password must be at least 8 characters\"",
        "Password rules: 8-64 characters",
        "pw: 12px",
        "sid: S-1-5-21-1004336348-1177238915-682003330-512",
    ];
    for line in &negatives {
        let f = find_secrets(line, &opts);
        assert!(f.is_empty(), "N4 false alarm on {line:?}: {f:?}");
    }

    // Real single-token secrets under stand-alone weak names still match.
    let real_tok = format!("{}9xQ2mZ7p", "AbCd");
    for line in [
        format!("{}: {real_tok}", "session"),
        format!("{}={real_tok}", "token"),
        format!("{}: {real_tok}", "sig"),
        format!("{}={real_tok}", "pass"),
    ] {
        let m = find_and_mask(&line, &opts);
        assert_eq!(m.count, 1, "real weak-name token missed in {line:?}");
        assert!(!m.text.contains(&real_tok));
    }

    // Line-start config-file quoted 4-word passphrase still matches.
    let phrase = format!("correct {} battery staple", "horse");
    let cfg = format!("pass{} = \"{phrase}\"\n", "word");
    let m_cfg = find_and_mask(&cfg, &opts);
    assert_eq!(m_cfg.count, 1);
    assert!(!m_cfg.text.contains(&phrase));
}
