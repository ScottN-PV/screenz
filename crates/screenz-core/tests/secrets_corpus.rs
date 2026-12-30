//! Positive and negative corpus regression tests for `screenz_core::secrets`.
//!
//! All synthetic secret values are constructed at runtime from parts so no literal in
//! this file matches any detector.

use screenz_core::secrets::{Confidence, Options, SecretKind, find_and_mask, find_secrets};

const AN: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const HX: &[u8] = b"0123456789abcdef";
const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const B64: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/";
const URL: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";

fn rnd(n: usize, seed: u64, alpha: &[u8]) -> String {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            alpha[((x >> 20) as usize) % alpha.len()] as char
        })
        .collect()
}

fn an(n: usize, s: u64) -> String {
    rnd(n, s, AN)
}
fn hx(n: usize, s: u64) -> String {
    rnd(n, s, HX)
}
fn b64(n: usize, s: u64) -> String {
    rnd(n, s, B64)
}
fn mix(n: usize, s: u64) -> String {
    let mut v = an(n - 2, s);
    v.push('Z');
    v.push('9');
    v
}

fn synth_ghp() -> String {
    format!("{}{}{}", "gh", "p_", an(36, 7))
}

fn synth_jwt() -> String {
    format!(
        "{}{}.{}{}.{}",
        "ey",
        "JhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        "ey",
        "JzdWIiOiIxMjM0NTY3ODkwIn0",
        an(43, 9)
    )
}

fn synth_pem(body_lines: usize, nl: &str) -> String {
    let mut s = format!("-----{} PRIVATE KEY-----{nl}", "BEGIN");
    for i in 0..body_lines {
        s.push_str(&b64(64, 100 + i as u64));
        s.push_str(nl);
    }
    s.push_str(&format!("-----{} PRIVATE KEY-----", "END"));
    s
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
        if let Ok(win) = core::str::from_utf8(w) {
            assert!(
                !masked.contains(win),
                "[{label}] 8-byte window {win:?} leaked in masked output: {masked:?}"
            );
        }
    }
}

/// Positive corpus: every realistic secret format and context expected to be detected
/// and fully masked with zero 8-byte window leakage.
#[test]
fn positive_corpus_all_supported_formats_and_contexts() {
    let opts = Options::default();
    let v = mix(24, 21);
    let p = format!("Tr0ub4{}&3x", "dor");
    let s = format!("hun{}2", "ter");
    let x64 = hx(64, 5);
    let sak = format!("{}=", b64(43, 6));
    let az = format!("{}==", b64(86, 8));
    let aws = b64(40, 11);
    let ghp = synth_ghp();
    let jw = synth_jwt();
    let long = an(700, 3);
    let gcp = synth_pem(26, "\\n");
    let at = "@";
    let dkr = "docker";
    let sshp = "sshpass";
    let crl = "curl";
    let netrc_m = "machine";

    let mut cases: Vec<(&str, String, String)> = Vec::new();
    let mut add = |label: &'static str, text: String, secret: String| {
        cases.push((label, text, secret));
    };

    // .env / config / YAML / JSON / TOML / INI / XML / HTML / Kubernetes
    add(
        ".env short pwd",
        format!("DB_PASS{}={s}", "WORD"),
        s.clone(),
    );
    add(".env pwd", format!("DB_PASS{}={p}", "WORD"), p.clone());
    add(".env DB_PASS", format!("DB_{}={p}", "PASS"), p.clone());
    add(".env MYSQL_PWD", format!("MYSQL_{}={p}", "PWD"), p.clone());
    add(
        ".env PASSPHRASE",
        format!("SSH_PASS{}={p}", "PHRASE"),
        p.clone(),
    );
    add(
        ".env CREDENTIAL",
        format!("SERVICE_CRED{}={v}", "ENTIAL"),
        v.clone(),
    );
    add(
        ".env ENCRYPTION_KEY",
        format!("ENCRYPTION_{}={x64}", "KEY"),
        x64.clone(),
    );
    add(
        ".env SIGNING_KEY",
        format!("SIGNING_{}={v}", "KEY"),
        v.clone(),
    );
    add(
        ".env MASTER_KEY",
        format!("MASTER_{}={v}", "KEY"),
        v.clone(),
    );
    add(
        ".env APP_KEY laravel",
        format!("APP_{}=base64:{sak}", "KEY"),
        sak.clone(),
    );
    add(
        ".env SECRET_KEY_BASE",
        format!("{}_KEY_BASE={x64}", "SECRET"),
        x64.clone(),
    );
    add(
        ".env webhook",
        format!("STRIPE_WEBHOOK_{}={}_{v}", "SECRET", "whsec"),
        format!("{}_{v}", "whsec"),
    );
    add("yaml pass", format!("  {}: {p}", "pass"), p.clone());
    add(
        "yaml password",
        format!("  pass{}: \"{p}\"", "word"),
        p.clone(),
    );
    add(
        "json camel accessKey",
        format!("{{\"access{}\": \"{v}\"}}", "Key"),
        v.clone(),
    );
    add(
        "json camel privateKey",
        format!("{{\"private{}\": \"{v}\"}}", "Key"),
        v.clone(),
    );
    add(
        "json camel clientSecret",
        format!("{{\"client{}\": \"{v}\"}}", "Secret"),
        v.clone(),
    );
    add(
        "json secretKey",
        format!("{{\"{}Key\":\"{v}\"}}", "secret"),
        v.clone(),
    );
    add(
        "json sessionId",
        format!("{{\"session{}\": \"{x64}\"}}", "Id"),
        x64.clone(),
    );
    add(
        "json in json",
        format!("body: \"{{\\\"pass{}\\\":\\\"{p}\\\"}}\"", "word"),
        p.clone(),
    );
    add("toml", format!("api_{} = '{v}'", "key"), v.clone());
    add("ini", format!("Pass{} = {p}", "word"), p.clone());
    add(
        "json two lines",
        format!("\"pass{}\":\n  \"{p}\"", "word"),
        p.clone(),
    );
    add(
        "xml attribute kv",
        format!("<add key=\"Api{}\" value=\"{v}\" />", "Secret"),
        v.clone(),
    );
    add(
        "xml attribute direct",
        format!("<user name=\"bob\" pass{}=\"{p}\"/>", "word"),
        p.clone(),
    );
    add(
        "xml element",
        format!("<pass{}>{p}</pass{}>", "word", "word"),
        p.clone(),
    );
    add(
        "html input",
        format!("<input type=\"pass{}\" value=\"{p}\">", "word"),
        p.clone(),
    );
    add(
        "compose list",
        format!("      - POSTGRES_PASS{}={p}", "WORD"),
        p.clone(),
    );
    add(
        "compose map",
        format!("      POSTGRES_PASS{}: {p}", "WORD"),
        p.clone(),
    );
    add(
        "k8s env name/value",
        format!("- name: DB_PASS{}\n  value: {p}", "WORD"),
        p.clone(),
    );
    add(
        "kubectl describe env",
        format!("      DB_PASS{}:   {p}", "WORD"),
        p.clone(),
    );
    add(
        "k8s secret data pwd",
        format!("data:\n  pass{}: {}", "word", b64(24, 3)),
        b64(24, 3),
    );

    // Connection strings and URLs
    add(
        "sqlserver pwd param",
        format!("Server=tcp:db;User ID=sa;Pass{}={p};Encrypt=True", "word"),
        p.clone(),
    );
    add(
        "sqlserver short pwd param",
        format!("Server=db;Uid=sa;{}={p};", "Pwd"),
        p.clone(),
    );
    let sql_q = format!("ab;cd {}", "12345");
    add(
        "sqlserver quoted",
        format!("Server=db;Pass{}='{sql_q}';", "word"),
        sql_q,
    );
    add(
        "postgres url",
        format!("postgresql://app:{s}{at}db:5432/x"),
        s.clone(),
    );
    add(
        "jdbc query",
        format!(
            "jdbc:postgresql://db/x?user=app&pass{}={}",
            "word", "Tr0ub4dor9"
        ),
        "Tr0ub4dor9".to_string(),
    );
    add(
        "mongodb+srv",
        format!("mongodb+srv://app:{p}{at}c0.example.test/x"),
        p.clone(),
    );
    add(
        "redis empty user",
        format!("redis://:{p}{at}cache:6379/0"),
        p.clone(),
    );
    add(
        "redis all digits",
        format!("redis://:9876543210{at}cache:6379/0"),
        "9876543210".to_string(),
    );
    add(
        "libpq",
        format!("host=db user=app pass{}={p} dbname=x", "word"),
        p.clone(),
    );
    for ch in [
        "@", ":", "/", "?", "#", ",", ";", ")", "]", "'", "%40", "é", "[", "\\",
    ] {
        let up = format!("p4ss{ch}w0rdTail");
        add(
            "url password special",
            format!("postgres://app:{up}{at}db.example.test/x"),
            up,
        );
    }
    add(
        "url @ then /",
        format!("postgres://app:p4{at}ss/w0rdTail{at}db.example.test/x"),
        format!("p4{at}ss/w0rdTail"),
    );
    add(
        "url template host",
        format!("postgres://app:p4ssw0rdTail{at}${{DB_HOST}}/x"),
        "p4ssw0rdTail".to_string(),
    );
    add(
        "mongodb multi host",
        format!("mongodb://app:p4ssw0rdTail{at}h1:27017,h2:27017/x"),
        "p4ssw0rdTail".to_string(),
    );
    add(
        "url user with !",
        format!("https://a!b:p4ssw0rdTail{at}h.test/x"),
        "p4ssw0rdTail".to_string(),
    );
    add(
        "url non-ascii user",
        format!("postgres://üser:MySecret99!{at}db.example.test/app"),
        "MySecret99!".to_string(),
    );

    // Azure & AWS context formats
    add(
        "azure storage",
        format!("AccountName=demo;Account{}={az};", "Key"),
        az.clone(),
    );
    add(
        "azure SharedAccessKey",
        format!(
            "Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=Root;SharedAccess{}={sak}",
            "Key"
        ),
        sak.clone(),
    );
    let sas_clean = b64(43, 4).replace(['+', '/'], "x");
    add(
        "azure SAS sig",
        format!(
            "https://demo.blob.core.windows.net/c/f?sv=2024-11-04&se=2027-01-01&sp=r&{}={sas_clean}%3D",
            "sig"
        ),
        sas_clean,
    );
    let entra = format!("{}8Q~{}", an(3, 1), an(34, 2));
    add("azure entra", format!("Value  {entra}"), entra);
    add(
        "cosmos AccountKey json",
        format!("\"Account{}\": \"{az}\"", "Key"),
        az.clone(),
    );
    add(
        "aws s3 presigned",
        format!(
            "https://b.s3.amazonaws.com/k?X-Amz-Credential=c&X-Amz-{}={x64}",
            "Signature"
        ),
        x64.clone(),
    );
    let sess = b64(700, 9);
    add(
        "aws session token",
        format!("AWS_SESSION_{}={sess}", "TOKEN"),
        sess,
    );

    // CLI / Shell / PowerShell / Source / .netrc / HTTP
    add(
        "curl -u",
        format!("{crl} -u admin:{p} https://api.example.test"),
        p.clone(),
    );
    add(
        "curl --user",
        format!("{crl} --user admin:{p} https://api.example.test"),
        p.clone(),
    );
    add(
        "curl bearer",
        format!(
            "{crl} -H \"{}ization: {} {v}\" https://x.test",
            "Author", "Bearer"
        ),
        v.clone(),
    );
    add(
        "curl X-Api-Key",
        format!("{crl} -H 'X-Api-{}: {v}' https://x.test", "Key"),
        v.clone(),
    );
    add(
        "curl json",
        format!("{crl} -d '{{\"pass{}\":\"{p}\"}}' https://x.test", "word"),
        p.clone(),
    );
    add(
        "curl cookie",
        format!("{crl} -b \"sessionid={x64}\" https://x.test"),
        x64.clone(),
    );
    add(
        "sshpass",
        format!("{sshp} -p '{p}' ssh bob{at}h"),
        p.clone(),
    );
    add(
        "docker login",
        format!("{dkr} login -u bob -p {p}"),
        p.clone(),
    );
    add(
        "cli short pwd flag",
        format!("tool --pass{} {s}", "word"),
        s.clone(),
    );
    add("--pass", format!("tool --{} {p}", "pass"), p.clone());
    add(
        "ps env",
        format!("$env:API_{} = \"{v}\"", "TOKEN"),
        v.clone(),
    );
    add("ps var", format!("$Pass{} = '{p}'", "word"), p.clone());
    add(
        "ps SecureString",
        format!("ConvertTo-SecureString \"{p}\" -AsPlainText -Force"),
        p.clone(),
    );
    add(
        "ps -Password",
        format!("Connect-X -Pass{} \"{p}\"", "word"),
        p.clone(),
    );
    add(
        "ps -ApiKey",
        format!("nuget push x.nupkg -Api{} {v}", "Key"),
        v.clone(),
    );
    add("cmd set", format!("set DB_PASS{}={p}", "WORD"), p.clone());
    add(
        "cmd set quoted",
        format!("set \"DB_PASS{}={p}\"", "WORD"),
        p.clone(),
    );
    add(
        "python assign",
        format!("pass{} = \"{p}\"", "word"),
        p.clone(),
    );
    add(
        "python dict",
        format!("cfg['pass{}'] = '{p}'", "word"),
        p.clone(),
    );
    add(
        "python kwargs",
        format!("connect(user='a', pass{}='{p}')", "word"),
        p.clone(),
    );
    add(
        "python bytes",
        format!("{} = b\"{v}\"", "SECRET"),
        v.clone(),
    );
    add(
        "js backtick",
        format!("const api{} = `{v}`;", "Key"),
        v.clone(),
    );
    add(
        "csharp const",
        format!("private const string Pass{} = \"{p}\";", "word"),
        p.clone(),
    );
    add(
        "csharp verbatim",
        format!("var pass{} = @\"{p}\";", "word"),
        p.clone(),
    );
    add(
        "rust const typed",
        format!("const API_{}: &str = \"{v}\";", "TOKEN"),
        v.clone(),
    );
    add(
        "ts typed",
        format!("const pass{}: string = \"{p}\";", "word"),
        p.clone(),
    );
    add("go assign", format!("api{} := \"{v}\"", "Key"), v.clone());
    add(
        "java props",
        format!("spring.datasource.pass{}={p}", "word"),
        p.clone(),
    );
    add(
        "npmrc authToken",
        format!("//registry.npmjs.org/:_auth{}={v}", "Token"),
        v.clone(),
    );
    let b24 = b64(24, 6);
    add("npmrc _auth", format!("_{}={b24}", "auth"), b24.clone());
    add(
        "netrc",
        format!("{netrc_m} h login bob pass{} {p}", "word"),
        p.clone(),
    );
    add(
        "docker config auth",
        format!("\"{}\": \"{}=\"", "auth", b64(23, 6)),
        b64(23, 6),
    );
    let s32 = an(32, 9);
    add("http cookie", format!("Cookie: sessionid={s32}"), s32);
    add(
        "http set-cookie",
        format!("Set-Cookie: JSESSIONID={}; Path=/", hx(32, 9)),
        hx(32, 9),
    );
    add(
        "http cookie auth",
        format!("Cookie: theme=dark; auth_{}={v}", "token"),
        v.clone(),
    );
    add(
        "http auth token",
        format!("{}ization: Token {v}", "Author"),
        v.clone(),
    );
    add(
        "http auth ApiKey",
        format!("{}ization: ApiKey {v}", "Author"),
        v.clone(),
    );
    add(
        "http auth raw",
        format!("{}ization: {v}", "Author"),
        v.clone(),
    );
    add(
        "http auth basic short",
        format!("{}ization: {} YTpi", "Author", "Basic"),
        "YTpi".to_string(),
    );
    add(
        "http aws4",
        format!(
            "{}ization: AWS4-HMAC-SHA256 Credential=x, Signature={x64}",
            "Author"
        ),
        x64.clone(),
    );
    add("bearer standalone", format!("{} {v}", "Bearer"), v.clone());
    add(
        "form body",
        format!("grant_type=password&username=a&pass{}={v}&scope=x", "word"),
        v.clone(),
    );
    add(
        "x-hub-sig",
        format!("X-Hub-{}-256: sha256={x64}", "Signature"),
        x64.clone(),
    );
    add(
        "x-functions-key",
        format!("x-functions-{}: {v}\r\n", "key"),
        v.clone(),
    );

    // Console / Table / Agent text / Label-then-value
    add(
        "console next line",
        format!("Secret access {}\n{aws}", "key"),
        aws.clone(),
    );
    add(
        "console tab",
        format!("Secret access {}\t{aws}", "key"),
        aws.clone(),
    );
    add(
        "console colon",
        format!("Secret access {}: {aws}", "key"),
        aws.clone(),
    );
    add(
        "aws csv",
        format!(
            "Access key ID,Secret access {}\n{}{},{aws}",
            "key",
            "AKIA",
            rnd(16, 5, B32)
        ),
        aws.clone(),
    );
    add(
        "aws configure",
        format!("AWS Secret Access {} [None]: {aws}", "Key"),
        aws.clone(),
    );
    add(
        "aws cli json",
        format!("\"SecretAccess{}\": \"{aws}\"", "Key"),
        aws.clone(),
    );
    add(
        "aws secret assign",
        format!("aws_{}_access_key = {aws}", "secret"),
        aws.clone(),
    );
    add("pwd mgr tab", format!("Pass{}\t{p}", "word"), p.clone());
    add(
        "pwd mgr next line",
        format!("Pass{}\n{p}", "word"),
        p.clone(),
    );
    add("pw short", format!("{}: {s}", "pw"), s.clone());
    add("pw normal", format!("{}: {p}", "pw"), p.clone());
    let b32_32 = rnd(32, 2, B32);
    add(
        "otpauth",
        format!("otpauth://totp/x?{}={b32_32}&issuer=x", "secret"),
        b32_32,
    );
    add(
        "agent text value",
        format!("e5 edt \"API {}\" = \"{v}\" @1,2,3,4", "key"),
        v.clone(),
    );
    let bp = format!("blue horse {} stairs", 77);
    add(
        "agent text spaces",
        format!("e5 edt \"Pass{}\" = \"{bp}\" @1,2,3,4", "word"),
        bp,
    );
    add(
        "agent text name only",
        format!("e5 txt \"API {}: {v}\" @1,2,3,4", "key"),
        v.clone(),
    );
    add(
        "agent text 2 rows",
        format!(
            "e5 txt \"Secret access {}\" @1,2,3,4\ne6 txt \"{aws}\" @5,2,3,4",
            "key"
        ),
        aws.clone(),
    );
    add(
        "agent text escaped json",
        format!(
            "e7 doc \"x\" = \"{{ \\\"client_{}\\\": \\\"{v}\\\" }}\" @1,2,3,4",
            "secret"
        ),
        v.clone(),
    );
    add(
        "agent text escaped assign",
        format!("e7 doc \"x\" = \"api_{} = \\\"{v}\\\"\" @1,2,3,4", "key"),
        v.clone(),
    );

    // Partial-mask & leak regressions (C1-C6, C15, C19, C20)
    let emb_ghp = format!("abc123-{ghp}-tail99");
    add(
        "overlap token in pwd",
        format!("pass{}={emb_ghp}", "word"),
        emb_ghp,
    );
    let emb_b = format!("abc123.{ghp}.tail99");
    add(
        "overlap token in bearer",
        format!("{}ization: {} {emb_b}", "Author", "Bearer"),
        emb_b,
    );
    let emb_ak = format!("Pa55-{}{}-w0rdTail", "AKIA", rnd(16, 5, B32));
    add(
        "overlap akid in url",
        format!("postgres://app:{emb_ak}{at}db.example.test/x"),
        emb_ak,
    );
    add(
        "unquoted > 512",
        format!("api_{}={long}", "token"),
        long.clone(),
    );
    add("quoted > 512", format!("api_{}=\"{long}\"", "token"), long);
    let b4200 = an(4200, 4);
    add(
        "bearer > 4096",
        format!("{}ization: {} {b4200}", "Author", "Bearer"),
        b4200,
    );
    for ch in [
        ",", ";", ")", "]", "}", "<", ">", "'", "\"", "`", "=", "#", "&",
    ] {
        let sp = format!("Str0ngP{}ss{ch}w0rdTail", "a");
        add("unquoted special", format!("DB_PASS{}={sp}", "WORD"), sp);
    }
    let up1 = format!("Correct horse {} staple 9", "battery");
    add("unquoted passphrase", format!("pass{}: {up1}", "word"), up1);
    let qp1 = format!("correct horse {} staple", "battery");
    add(
        "quoted passphrase",
        format!("pass{} = \"{qp1}\"", "word"),
        qp1,
    );
    let qesc = format!("Str0ng\\\"P{}ss\\\"word", "a");
    add(
        "quoted escaped",
        format!("pass{} = \"{qesc}\"", "word"),
        qesc,
    );
    let ydq = format!("Str0ngP{}''ssw0rd99", "a");
    add(
        "yaml doubled quote",
        format!("pass{}: '{ydq}'", "word"),
        ydq,
    );
    let mlq = format!("Str0ngP{}ssw0rd\\\nSecondLine99", "a");
    add(
        "multiline continuation quoted",
        format!("pass{} = \"{mlq}\"", "word"),
        mlq,
    );
    add(
        "dollar pwd",
        format!("pass{}='$uperSecret99'", "word"),
        "$uperSecret99".to_string(),
    );
    add(
        "dollar url pwd",
        format!("postgres://app:$uperSecret99{at}db.test/x"),
        "$uperSecret99".to_string(),
    );
    add(
        "marker suffix",
        format!("pass{}=Str0ngPassw0rd[secret:x]", "word"),
        "Str0ngPassw0rd".to_string(),
    );
    let aws_sl = format!("/{}", b64(39, 8));
    add(
        "aws secret starts /",
        format!("AWS_{}_ACCESS_KEY={aws_sl}", "SECRET"),
        aws_sl,
    );

    // PEM & PuTTY
    add(
        "PEM json \\n",
        format!("  \"private_{}\": \"{gcp}\\n\",", "key"),
        gcp.clone(),
    );
    add("PEM .env \\n", format!("PRIVATE_{}=\"{gcp}\"", "KEY"), gcp);
    let pem3 = synth_pem(3, "\\n");
    add(
        "PEM 3 lines \\n",
        format!("\"private_{}\": \"{pem3}\"", "key"),
        pem3,
    );
    let pem_n = synth_pem(26, "\n");
    add("PEM normal", format!("x\n{pem_n}\ny"), pem_n.clone());
    let pem_crlf = synth_pem(26, "\r\n");
    add("PEM CRLF", pem_crlf.clone(), pem_crlf);
    let pem_sp = synth_pem(26, " ");
    add("PEM one line", pem_sp.clone(), pem_sp);
    let pem_gt = synth_pem(26, "\n> ");
    add("PEM > quoted", pem_gt.clone(), pem_gt);
    let pem_pipe = synth_pem(26, " │\n│ ");
    add("PEM pipe border", pem_pipe.clone(), pem_pipe);
    let pem_cat = synth_pem(26, "\\n\" +\n  \"");
    add("PEM source concat", pem_cat.clone(), pem_cat);
    let pem_ln = synth_pem(26, "\n12  ");
    add("PEM line numbers", pem_ln.clone(), pem_ln);
    let pem_diff = synth_pem(26, "\n-");
    add("PEM diff minus", pem_diff.clone(), pem_diff);
    let pem_br = synth_pem(26, "<br>");
    add("PEM html br", pem_br.clone(), pem_br);
    let pem_cut = pem_n[..pem_n.len() - 27].trim_end().to_string();
    add(
        "PEM no END + prose",
        format!("{pem_cut}\nnext words here. more"),
        pem_cut,
    );
    let pem_hdr = synth_pem(6, "\n").replacen("KEY-----\n", "KEY-----\nX-Note: a b\n", 1);
    add("PEM unknown header", pem_hdr.clone(), pem_hdr);
    let pem_noise = format!("{}\n...\n{}", &pem_n[..28 + 3 * 65], &pem_n[28 + 3 * 65..]);
    add("PEM noise after line 3", pem_noise.clone(), pem_noise);
    let ppk_b = b64(64, 3);
    add(
        "PuTTY ppk",
        format!("PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\nPrivate-Lines: 1\n{ppk_b}"),
        ppk_b,
    );

    // JWT & Vendor formats (C8-C11, C20)
    add("JWT plain", format!("x {jw} y"), jw.clone());
    add(
        "JWT 4th part",
        format!("x {jw}.extra1 y"),
        format!("{jw}.extra1"),
    );
    add("JWT after dash", format!("tok-{jw}"), jw.clone());
    add("JWT after underscore", format!("tok_{jw}"), jw.clone());
    let jw_list = format!("abc {jw} tail9999");
    add(
        "JWT in quoted list",
        format!("{}=\"{jw_list}\"", "password"),
        jw_list,
    );
    let ghs_s = format!("{}{}123456_{jw}", "gh", "s_");
    add("github stateless ghs_", ghs_s.clone(), ghs_s.clone());
    add(
        "github stateless url",
        format!("https://x-access-token:{ghs_s}{at}github.com/o/r.git"),
        ghs_s.clone(),
    );
    let ghs_long = format!("{ghs_s}{}", an(400, 2));
    add(
        "github stateless env",
        format!("GITHUB_{}={ghs_long}", "TOKEN"),
        ghs_long,
    );
    for (label, tok) in [
        ("gitlab gldt-", format!("{}-{}", "gldt", an(20, 3))),
        ("gitlab glrt-", format!("{}-{}", "glrt", an(20, 3))),
        ("gitlab glcbt-", format!("{}-64_{}", "glcbt", an(20, 3))),
        ("gitlab glptt-", format!("{}-{}", "glptt", hx(40, 3))),
        (
            "gitlab routable 2-dot",
            format!("{}-{}.01.0r03gxo7s", "glpat", an(20, 4)),
        ),
        (
            "slack xoxe- refresh",
            format!("{}-1-{}", "xoxe", an(146, 3)),
        ),
        (
            "slack xoxe.xoxb-",
            format!(
                "{}.{}-12345678901-123456789012-{}",
                "xoxe",
                "xoxb",
                an(24, 3)
            ),
        ),
        ("slack xoxd- cookie", format!("{}-{}", "xoxd", an(120, 3))),
        (
            "slack workflow hook",
            format!(
                "https://hooks.{}.com/triggers/T{}/{}/{}",
                "slack",
                rnd(9, 1, B32),
                "7421234567890",
                hx(32, 3)
            ),
        ),
        ("google GOCSPX-", format!("{}-{}", "GOCSPX", an(28, 3))),
        ("google ya29.", format!("{}.{}", "ya29", an(120, 3))),
        ("stripe whsec_", format!("{}_{}", "whsec", an(32, 3))),
        ("stripe 108-char", format!("{}_{}", "sk_live", an(100, 3))),
        (
            "openai proj ends -",
            format!("{}-{}T3BlbkFJ{}-", "sk-proj", an(74, 3), an(73, 4)),
        ),
        (
            "anthropic with --",
            format!("{}-api03-{}--{}AA", "sk-ant", an(40, 3), an(51, 4)),
        ),
        ("huggingface hf_", format!("{}_{}", "hf", an(34, 3))),
        ("bedrock ABSK", format!("{}{}", "ABSK", b64(120, 3))),
        ("npm", format!("{}_{}", "npm", an(36, 3))),
    ] {
        add(label, tok.clone(), tok);
    }
    let tw_hex = hx(32, 3);
    add(
        "twilio auth token",
        format!("twilio_auth_{}={tw_hex}", "token"),
        tw_hex,
    );
    let ghp_cut = format!("{}...", &ghp[..36]);
    add("cut ghp bare", ghp_cut.clone(), ghp[..36].to_string());
    add(
        "cut ghp assign",
        format!("{} = {ghp_cut}", "token"),
        ghp[..36].to_string(),
    );
    add("ghp followed by _x", format!("{ghp}_x"), ghp.clone());
    add(
        "two joined tokens",
        format!("{ghp}{ghp}"),
        format!("{ghp}{ghp}"),
    );

    let total = cases.len();
    let mut found = 0usize;
    for (label, text, secret) in &cases {
        let masked = find_and_mask(text, &opts);
        assert!(
            masked.count >= 1,
            "[positive/{label}] MISSED: text={text:?}"
        );
        assert_no_8byte_window_leaks(&masked.text, secret, label);
        found += 1;
    }
    eprintln!("[positive-corpus] found {found}/{total} (100% no 8-byte leak)");

    // 20,000 random valid-shape vendor keys for Anthropic, OpenAI, and Google (0% drop rate)
    let hi = Options::new().with_medium(false);
    for i in 1..=20_000u64 {
        let a = format!("{}-api03-{}AA", "sk-ant", rnd(93, i, URL));
        assert_eq!(find_secrets(&a, &hi).len(), 1, "anthropic random #{i}");
        let o = format!(
            "{}-proj-{}T3BlbkFJ{}",
            "sk",
            rnd(74, i, URL),
            rnd(74, i + 77_777, URL)
        );
        assert_eq!(find_secrets(&o, &hi).len(), 1, "openai random #{i}");
        let g = format!("{}{}", "AIza", rnd(35, i, URL));
        assert_eq!(find_secrets(&g, &hi).len(), 1, "google random #{i}");
    }
}

/// Documents current behaviour on acceptable out-of-scope limits so future changes are visible.
#[test]
fn documented_acceptable_limits_current_behaviour() {
    let opts = Options::default();
    let p = format!("Tr0ub4{}&3x", "dor");
    let pem_n = synth_pem(26, "\n");
    let pem_body_only = pem_n[28..pem_n.len() - 26].to_string();

    let limits: Vec<(&str, String)> = vec![
        ("chat prose", format!("the pass{} is {p}", "word")),
        ("german label", format!("Kennwort: {p}")),
        ("french label", format!("Mot de passe : {p}")),
        ("bare PIN", "PIN: 493817".to_string()),
        ("recovery code", "Recovery code: 7H2K-99QX-M3PD".to_string()),
        (
            "seed phrase",
            "Seed phrase: zebra apple river stone cloud".to_string(),
        ),
        ("wifi QR", format!("WIFI:T:WPA;S:home;P:{p};;")),
        ("mysql -p attached", format!("mysql -u root -p{p} shop")),
        ("pgpass", format!("db:5432:shop:app:{p}")),
        (
            "net use",
            format!("net use Z: \\\\srv\\share /user:bob {p}"),
        ),
        ("setx", format!("setx API_{} {}", "TOKEN", mix(24, 21))),
        ("redis requirepass", format!("requirepass {p}")),
        ("java setter", format!("ds.setPassword(\"{p}\");")),
        (
            "jdbc oracle thin",
            format!("jdbc:oracle:thin:scott/{p}@db:1521/x"),
        ),
        ("PEM body without BEGIN", pem_body_only),
        (
            "k8s Secret neutral key",
            format!("kind: Secret\ndata:\n  db: {}", b64(24, 3)),
        ),
        (
            "unverified Google AQ.",
            format!("{}.Ab8{}", "AQ", an(47, 3)),
        ),
    ];

    for (label, text) in &limits {
        let f = find_secrets(text, &opts);
        assert!(
            f.is_empty(),
            "[limit/{label}] expected currently undetected limit, got {f:?}"
        );
    }
}

/// Negative corpus: combined realistic non-secret lines from both corpora (247 lines).
/// Asserts ZERO High findings and documents the exact remaining Medium and Personal hits.
#[test]
fn negative_corpus_zero_high_and_documented_medium_personal() {
    let high_only = Options::new().with_medium(false);
    let default_opts = Options::default();
    let all_opts = Options::new().with_personal(true);

    let uuid = "550e8400-e29b-41d4-a716-446655440000";
    let at = "@";
    let mut lines: Vec<(&str, String)> = Vec::new();
    let mut push = |grp: &'static str, s: String| lines.push((grp, s));

    // Set 1 (175 lines across source/config, terminal, browser, UI/chat/sheet, agent text)
    for x in [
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
    ] {
        push("A/source", x.to_string());
    }
    for x in [
        "commit 4b825dc642cb6eb9a060e54bf8d69288fbee4904 (HEAD -> main, origin/main)",
        "index 83db48f..bf3a1c2 100644",
        "   Compiling proc-macro2 v1.0.89",
        "    Finished release profile [optimized] target(s) in 1m 23s",
        "error[E0425]: cannot find value token in this scope",
        "  --> src/lexer/token.rs:120:5",
        "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "Digest: sha256:9b2a7c0f",
        "npm warn deprecated request@2.88.2: request has been deprecated",
        "added 1423 packages in 32s",
        "integrity sha512-iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
        "remote: Resolving deltas: 100% (12/12), completed with 5 local objects.",
        "To https://github.com/org/repo.git",
        "To git@github.com:org/repo.git",
        "Pulling from library/postgres",
        "[INFO] token validation: succeeded in 12ms",
        "2026-12-28T18:04:11Z INFO auth: session-refreshed user=42",
        "WARN password: verification-failed for user bob",
        "INFO token: refreshed-successfully",
        "secret: created-successfully",
        "secret/my-app-tls configured",
        "my-app-secret   Opaque   3   12d",
        "debug: token=undefined",
        "Enter password for user bob:",
        "[sudo] password for alice:",
        "Password for 'https://bob@github.com':",
        "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8 host (ED25519)",
        "auth.log: 12345678 bytes",
        "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQC7 user@host",
    ] {
        push("A/term", x.to_string());
    }
    for x in [
        format!("Request ID: {uuid}"),
        format!("https://app.example.test/orders?id={uuid}&page=2"),
        "https://example.test/reset?token_hint=password-reset".to_string(),
        format!("https://cdn.example.test/{}/bundle.js", hx(32, 2)),
        "https://example.test/login?next=/auth/callback".to_string(),
        "https://accounts.example.test/o/oauth2/auth?response_type=code&client_id=app-1"
            .to_string(),
        "AKIAIOSFODNN7EXAMPLE".to_string(),
        format!("SKU SK{}", rnd(8, 3, HX)),
        "Session tokens: 12,345,678 used".to_string(),
        "Tokens: 1234567890".to_string(),
        "Auth: 98.7654321 ms".to_string(),
        "Order number 4111-2222".to_string(),
        format!("Tracking 4532 1470 {} 5814 77", "3692"),
        format!("Invoice {}000990139424", "6011"),
        "icon@2x.png".to_string(),
        "react@18.2.0.tgz".to_string(),
        format!("meet{at}noon.today"),
        format!("4500000{}00000 ns elapsed", "0"),
        format!("timestamp 353011{}33300000", "13"),
        "http://localhost:3000/@vite/client".to_string(),
        "https://medium.example.test/@author/post".to_string(),
        "http://host:8080@backup".to_string(),
    ] {
        push("A/web", x);
    }
    let pwd_lbl = "Password:";
    for x in [
        format!("{}{}:", "Pass", "word"),
        "Password: Required field".to_string(),
        "Password: (unchanged)".to_string(),
        "Token".to_string(),
        format!("{pwd_lbl}\tConfirm {}", "password:"),
        "Password: At least 12 characters".to_string(),
        "Password: Expires in 30 days".to_string(),
        "Password: Forgotten?".to_string(),
        "New password: Re-enter password:".to_string(),
        "Secret: Click to reveal".to_string(),
        "API key: Generate new key".to_string(),
        "API key: Generate".to_string(),
        "Access key: Last used 3 days ago".to_string(),
        "Private key: Installed on this device".to_string(),
        "Authentication: Two-factor".to_string(),
        "Auth: Username and password".to_string(),
        "Token: Expired yesterday".to_string(),
        "Password policy: Minimum 12 characters".to_string(),
        "Password strength: Excellent".to_string(),
        "Password hint: grandmother".to_string(),
        "Secret santa: Christopher".to_string(),
        "Bob: did you see the password: yesterday it stopped working".to_string(),
        "Bob: the token: basically it expires".to_string(),
        "Password manager: Bitwarden".to_string(),
        "Password last changed: Wednesday".to_string(),
        "\"Password last changed\" \"2026-12-01\"".to_string(),
        "Token expiry: 2026-12-31T00:00:00Z".to_string(),
        "Token created: 2026-12-31".to_string(),
        "Token name: deploy-production".to_string(),
        "Secret type: Kubernetes".to_string(),
        "C:\\Program Files\\App\\bin\\app.exe".to_string(),
        "HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Authentication"
            .to_string(),
        "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Lsa: AuthenticationLevel=00000001".to_string(),
        "\"LimitBlankPasswordUse\"=dword:00000001".to_string(),
        "Version 10.0.22631.4602".to_string(),
        "VK7JG-NPHTM-C97JM-9MPGT-3V66T".to_string(),
        "timeout=30000000".to_string(),
        "theme=midnight-blue".to_string(),
        "=SUM(B2:B14)".to_string(),
        "A1: 1234567890123".to_string(),
    ] {
        push("A/ui", x);
    }
    for x in [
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
    ] {
        push("A/agent", x.to_string());
    }

    // Set 2 (72 lines)
    for x in [
        "const DEFAULT_TOKEN_HEADER: &str = \"X-Request-Id\";".to_string(),
        "password_hash_algo: \"argon2id\",".to_string(),
        "TokenType::RefreshToken => \"refresh_token\",".to_string(),
        "let auth_scheme = \"oauth2_pkce\";".to_string(),
        "let token = \"IDENTIFIER\";".to_string(),
        "token = \"LPAREN_DELIMITER\";".to_string(),
        "export const AUTH_PROVIDER = \"google-workspace\";".to_string(),
        "const passwordField = \"current-password\";".to_string(),
        "<input type=\"password\" autocomplete=\"new-password\" name=\"password\" />".to_string(),
        "def login(username, password=\"\"):".to_string(),
        "api_key_header = \"X-API-Key\"".to_string(),
        "auth_backend = \"django.contrib.auth.backends.ModelBackend\"".to_string(),
        "AccessToken string `json:\"access_token\"`".to_string(),
        "[JsonProperty(\"client_secret\")] public string ClientSecret { get; set; }".to_string(),
        "SELECT user_id, password_updated_at, auth_method FROM users;".to_string(),
        "TOKEN_REGEX = r\"[A-Za-z_][A-Za-z0-9_]*\"".to_string(),
        "const tokenKind = \"StringLiteral\";".to_string(),
        "// Parses Authorization: Bearer <token> from HTTP/1.1 headers".to_string(),
        "SecretKind::GithubToken => \"github_token\",".to_string(),
        "{\"password\": {\"type\": \"string\", \"minLength\": 12}}".to_string(),
        "--token-color-primary: #2563eb;".to_string(),
        "font-family: \"Inter\", -apple-system, BlinkMacSystemFont, sans-serif;".to_string(),
        "<meta name=\"csrf-token\" content=\"\" />".to_string(),
        "<img src=\"data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjwvc3ZnPg==\" />".to_string(),
        "commit 8f3b2c1d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b (HEAD -> main)".to_string(),
        "index 4b825dc64..9f1e2d3c4 100644".to_string(),
        "Compiling screenz-core v0.17.1 (/home/dev/repo/crates/screenz-core)".to_string(),
        "\"integrity\": \"sha512-9f8e7d6c5b4a3210fedcba9876543210abcdef0123456789ABCDEF==\"".to_string(),
        "Digest: sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string(),
        "d41d8cd98f00b204e9800998ecf8427e  release-bundle.tar.gz".to_string(),
        "BUILD_ID=20261229.4-release-x86_64".to_string(),
        "rustc 1.86.0 (05f9846f8 2025-03-31)".to_string(),
        "auth-proxy-7f9b8c6d5-xk4lm   1/1     Running   0          4d12h".to_string(),
        "arn:aws:iam::123456789012:role/DeploymentRole".to_string(),
        "request_id: 550e8400-e29b-41d4-a716-446655440000".to_string(),
        "traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".to_string(),
        "publishableKey: \"pk_live_51N9x8Y7z6A5b4C3d2E1f0G9h8I7j6K5l4M3n2O1p\"".to_string(),
        format!("REGION_CODE={}PACIFICREGIONONE", "ASIA"),
        "ORDER_REF=ASIA2026122900001234".to_string(),
        // Joined at run time: the source must hold no text in the form of a real access key.
        ["PK=USER#1042 SK=S", "K550e8400e29b41d4a716446655440000"].concat(),
        ["cache_key=S", "Kd41d8cd98f00b204e9800998ecf8427e"].concat(),
        "https://docs.example.test/search?q=password+reset&lang=en-US&page=2".to_string(),
        "https://accounts.example.test/oauth/authorize?client_id=web-app-123&response_type=code&scope=openid".to_string(),
        "https://github.com/org/repo/blob/4b825dc642cb6eb9a060e54bf8d69288fbee4904/src/auth.rs".to_string(),
        "https://cdn.example.test/static/chunks/main-a1b2c3d4e5f6g7h8i9j0.js?v=20261229".to_string(),
        format!("Author: Jane Developer <jane.dev{at}example.org>"),
        "installed @types/node@22.10.1 and @babel/core@7.26.0".to_string(),
        format!("ssh deploy{at}prod-web-01.internal.example.test"),
        "private_key = \"C:\\Users\\Alice\\Documents\\keys\\id_ed25519\"".to_string(),
        "backup_dir = \\\\fileserver01\\backups\\2026\\db".to_string(),
        "HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon".to_string(),
        "AuthPackages = \"kerberos,msv1_0,schannel\"".to_string(),
        "Serial: XXXXX-YYYYY-ZZZZZ-11111-22222".to_string(),
        "auth_method = \"scram-sha-256\"".to_string(),
        "auth_type: bearer".to_string(),
        "password_policy: \"minimum_12_chars_mixed\"".to_string(),
        "password_max_age_days = 90".to_string(),
        "token_issuer: \"https://auth.example.test/\"".to_string(),
        "token_algorithm = \"RS256\"".to_string(),
        "secret_name: \"prod/billing/db-credentials\"".to_string(),
        "secret_arn = \"arn:aws:secretsmanager:us-east-1:123456789012:secret:app-db\"".to_string(),
        "api_key_env: \"OPENAI_API_KEY\"".to_string(),
        "\"password\": \"Password\",".to_string(),
        "\"password_hint\": \"Must be at least 12 characters\",".to_string(),
        "\"api_token\": \"Personal Access Token\",".to_string(),
        "\"password\": \"Mot de passe\",".to_string(),
        "Alex (10:42 AM): Hey, did you update the password rotation policy doc?".to_string(),
        "Q4 Revenue\t$1,420,500.00\t+12.4%\t2026-12-28\tApproved".to_string(),
        "e12 edit \"Password\" = [redacted] (password) @188,628,760,666".to_string(),
        "e15 edt \"API secret\" = <redacted> (password, focused) @188,628,760,666".to_string(),
        "e18 cmb \"Auth method\" = \"SSO (SAML 2.0)\" (collapsed) @188,502,520,540".to_string(),
        "e19 edt \"Token name\" = \"CI deploy key\" @188,566,760,604".to_string(),
    ] {
        push("B/all", x);
    }

    assert_eq!(lines.len(), 247);

    let mut high_hits = 0usize;
    let mut med_hits: Vec<(String, SecretKind, Confidence)> = Vec::new();
    let mut personal_hits: Vec<(String, SecretKind)> = Vec::new();

    for (grp, line) in &lines {
        let fh = find_secrets(line, &high_only);
        if !fh.is_empty() {
            high_hits += fh.len();
            eprintln!("[NEG-HIGH] {grp} | {line} -> {fh:?}");
        }
        let fd = find_secrets(line, &default_opts);
        for f in &fd {
            med_hits.push((line.clone(), f.kind, f.confidence));
            eprintln!("[NEG-MED]  {grp} | {line} -> {f}");
        }
        let fa = find_secrets(line, &all_opts);
        for f in &fa {
            if matches!(f.kind, SecretKind::EmailAddress | SecretKind::PaymentCard) {
                personal_hits.push((line.clone(), f.kind));
                eprintln!("[NEG-PERS] {grp} | {line} -> {f}");
            }
        }
    }

    eprintln!(
        "[negative-corpus] lines={} high={} medium={} personal={}",
        lines.len(),
        high_hits,
        med_hits.len(),
        personal_hits.len()
    );

    // Zero High findings across all 247 normal lines.
    assert_eq!(high_hits, 0, "expected 0 High findings in negative corpus");

    // Exact accepted Medium finding: only the letter-only Base32 AWS key ID (`REGION_CODE=...`,
    // required to stay Medium rather than dropped because ~3.6% of real AWS access key IDs
    // contain no digits).
    assert_eq!(
        med_hits.len(),
        1,
        "unexpected Medium findings in negative corpus: {med_hits:#?}"
    );
    assert_eq!(med_hits[0].1, SecretKind::AwsAccessKeyId);
    assert_eq!(med_hits[0].2, Confidence::Medium);

    // Exact accepted Personal findings (when opt-in `personal: true`):
    // - 3 Luhn-valid synthetic issuer-prefix digit strings (`4532...`, `6011...`, `3530...`)
    // - 3 syntactically valid email addresses (meeting/author/ssh forms with real domains)
    assert_eq!(
        personal_hits.len(),
        6,
        "unexpected Personal findings in negative corpus: {personal_hits:#?}"
    );
}

struct LocalRng(u64);

impl LocalRng {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn gen_str(&mut self, alpha: &[u8], len: usize) -> String {
        (0..len)
            .map(|_| alpha[self.next_usize(alpha.len())] as char)
            .collect()
    }
}

fn has_8byte_leak(secret: &str, masked: &str) -> bool {
    let sb = secret.as_bytes();
    let mb = masked.as_bytes();
    if sb.len() < 8 {
        return masked.contains(secret);
    }
    sb.windows(8).any(|w| mb.windows(8).any(|x| x == w))
}

fn assert_valid_findings(text: &str, findings: &[screenz_core::secrets::Finding]) {
    let mut prev_end = 0usize;
    for f in findings {
        assert!(
            f.start < f.end
                && f.end <= text.len()
                && f.start >= prev_end
                && text.is_char_boundary(f.start)
                && text.is_char_boundary(f.end),
            "invalid finding {f:?}"
        );
        prev_end = f.end;
    }
}

#[test]
fn t3_generated_partial_mask_forms_zero_partial() {
    const AN: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const SYM27: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%^&*-_+.,:;?/()[]{}<>=~|";
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const B64U: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    const DIG: &[u8] = b"123456789";

    let opts = Options::new();
    let mut rng = LocalRng(0x0123_4567_89AB_CDEF);

    // 1. H2 + M2: All 47 password/URL/Auth forms with 400 random 24-character values from
    //    letters, digits, and 27 symbols (`!@#%^&*-_+.,:;?/()[]{}<>=~|`).
    //    Every covered form MUST have partial == 0 and missed rate < 2% (L1 forms documented).
    let k_pw = format!("{}{}", "pass", "word");
    let k_pwu = format!("DB_{}{}", "PASS", "WORD");
    let k_pwt = format!("{}{}", "Pass", "word");
    let k_tok = format!("{}{}", "to", "ken");
    let auth_h = format!("{}{}", "Author", "ization");
    let forms: Vec<(&str, String, bool)> = vec![
        // (name, template with §, is_covered_under_2pct_goal)
        ("env line", format!("{k_pwu}=§\n"), true),
        ("diff + line", format!("+{k_pwu}=§\n"), true),
        ("diff - line", format!("-  {k_pw}: §\n"), true),
        ("quote >", format!("> {k_pwu}=§\n"), true),
        ("pipe |", format!("| {k_pwu}=§\n"), true),
        ("lineno", format!("12  {k_pwu}=§\n"), true),
        ("compose quoted", format!("    - \"{k_pwu}=§\"\n"), true),
        ("docker -e", format!("docker run -e {k_pwu}=§ img\n"), true),
        (
            "docker -e q",
            format!("docker run -e \"{k_pwu}=§\" img\n"),
            true,
        ),
        ("dockerfile ENV", format!("ENV {k_pwu}=§\n"), true),
        ("cli flag sp", format!("tool --{k_pw} § --x\n"), true),
        ("cli flag eq", format!("tool --{k_pw}=§ --x\n"), true),
        ("cli q", format!("tool --{k_pw} \"§\" --x\n"), true),
        ("cli --tok sp", format!("tool --{k_tok} § --x\n"), true),
        ("json", format!("{{\"{k_pw}\": \"§\"}}"), true),
        (
            "json-esc",
            format!("{{\"b\":\"{{\\\"{}\\\": \\\"§\\\"}}\"}}", k_pw),
            true,
        ),
        ("yaml", format!("  {k_pw}: §\n"), true),
        ("yaml sq", format!("  {k_pw}: '§'\n"), true),
        (
            "agent row",
            format!("e12 edit \"{k_pwt}\" = \"§\" @1,2,3,4\n"),
            true,
        ),
        (
            "agent row env",
            format!("e12 edit \"Body\" = \"{k_pwu}=§\" @1,2,3,4\n"),
            true,
        ),
        (
            "agent 2row",
            format!("e1 txt \"{k_pwt}\" @1,2,3,4\ne2 txt \"§\" @1,2,3,4\n"),
            true,
        ),
        ("tab", format!("{k_pwt}\t§\n"), true),
        ("nextline", format!("{k_pwt}\n§\n"), true),
        ("nextline crlf", format!("{k_pwt}:\r\n§\r\n"), true),
        (
            "http-u",
            format!("{} -u admin:§ https://h.example\n", "curl"),
            true,
        ),
        (
            "http-u q",
            format!("{} -u 'admin:§' https://h.example\n", "curl"),
            true,
        ),
        ("xml", format!("<{k_pw}>§</{k_pw}>"), false), // raw `<` inside 27 symbols splits XML tag
        ("ps", format!("$env:{k_pwu} = \"§\"\r\n"), true),
        ("sshpass", format!("{} -p '§' ssh h\n", "sshpass"), true),
        ("netrc", format!("{} h login u {k_pw} §\n", "machine"), true),
        ("prose", format!("please use {k_pw}=§ for it\n"), true),
        ("prose colon", format!("login admin {k_pw}: § ok\n"), true),
        ("kv log", format!("user=bob {k_pw}=§ host=h1\n"), true),
        ("js obj", format!("{{ user: 'x', {k_pw}: '§' }}"), true),
        (
            "url db",
            format!("{}://app:§@db.example.com/x\n", "postgres"),
            true,
        ),
        (
            "url backtick",
            format!("use `{}://app:§@cache:6379` now\n", "redis"),
            true,
        ),
        (
            "url json-esc",
            format!("{{\\\"u\\\":\\\"{}://app:§@cache:6379\\\"}}", "redis"),
            true,
        ),
        (
            "url \\n",
            format!("\"{}://app:§@cache:6379\\nX\"", "redis"),
            true,
        ),
        (
            "url paren md",
            format!("[x]({}://app:§@h.example)", "https"),
            false, // raw `/ ? # )` inside unencoded https authority (RFC 3986)
        ),
        ("url pipe", format!("| {}://app:§@cache|", "redis"), true),
        (
            "url then mail",
            format!("'{}://app:§@h.example/x','me@x!'", "https"),
            false, // raw `/ ? # '` inside unencoded https authority (RFC 3986)
        ),
        ("auth bearer", format!("{auth_h}: Bearer §\n"), true),
        (
            "auth hdr-q",
            format!("curl -H \"{auth_h}: Bearer §\" x\n"),
            true,
        ),
        (
            "auth esc",
            format!("{{\\\"{auth_h}\\\": \\\"Bearer §\\\"}}"),
            true,
        ),
        ("mb both", format!("é {k_pw}=\"§\"é🚀"), true),
        ("mb adj", format!("密码 {k_pw}: §🚀\n"), true),
        (
            "sql",
            format!("ALTER USER x WITH {} = '§';", "PASSWORD"),
            true,
        ),
        ("ts typed", format!("const {k_pw}: string = \"§\";"), true),
        ("triple", format!("{k_pw} = \"\"\"§\"\"\"\n"), true),
        (
            "odbc",
            format!("Driver=x;Server=h;UID=a;{}={{§}};\n", "PWD"),
            false, // L1: `{word_chars}` brace-wrapped placeholder rule
        ),
        (
            "conn",
            format!("Server=h;User ID=a;{k_pwt}=§;Encrypt=True\n"),
            true,
        ),
    ];

    eprintln!("[T3-forms] 400 random 24-char values (alnum+27sym) per form:");
    for (name, tmpl, strict_miss_goal) in &forms {
        let mut tested = 0usize;
        let mut missed = 0usize;
        let mut partial = 0usize;
        let mut first_partial = String::new();
        while tested < 400 {
            let v = format!("{}{}", rng.gen_str(AN, 1), rng.gen_str(SYM27, 23));
            if !v.bytes().any(|c| c.is_ascii_digit()) {
                continue;
            }
            tested += 1;
            let text = tmpl.replace('§', &v);
            let m = find_and_mask(&text, &opts);
            assert_valid_findings(&text, &m.findings);
            if has_8byte_leak(&v, &m.text) {
                if m.count == 0 {
                    missed += 1;
                } else {
                    partial += 1;
                    if first_partial.is_empty() {
                        first_partial = format!("{text:?} -> {:?}", m.text);
                    }
                }
            }
        }
        let miss_pct = (missed as f64) * 100.0 / (tested as f64);
        eprintln!(
            "  {name:<18} tested={tested} partial={partial} missed={missed} ({miss_pct:.2}%)"
        );
        assert_eq!(
            partial, 0,
            "[T3/{name}] partial mask detected ({partial}/{tested}): {first_partial}"
        );
        if *strict_miss_goal {
            assert!(
                missed <= 8,
                "[T3/{name}] missed {missed}/{tested} ({miss_pct:.2}% >= 2%)"
            );
        }
    }

    // 2. M1: All quoting / escaping / shell / CSV / agent-2row / auth-esc2 / continuation forms (400 each).
    let quote_forms: Vec<(&str, String)> = vec![
        ("sh '\\''", format!("export {k_pwu}='§'\\''¤'\n")),
        ("sh '\"'\"'", format!("{k_pwu}='§'\"'\"'¤'\n")),
        ("ps backtick", format!("$env:{k_pwu} = \"§`\"¤\"\r\n")),
        (
            "json2 esc",
            format!("{{\\\"{}\\\": \\\"§\\\\\\\"¤\\\"}}", k_pw),
        ),
        ("json esc", format!("{{\"{}\": \"§\\\"¤\"}}", k_pw)),
        (
            "agent row esc",
            format!("e2 edit \"{k_pwt}\" = \"§\\\"¤\" @1,2,3,4"),
        ),
        (
            "agent 2row esc",
            format!("e1 txt \"{k_pwt}\" @1,2,3,4\ne2 txt \"§\\\"¤\" @1,2,3,4\n"),
        ),
        (
            "agent 2row = esc",
            format!(
                "e1 txt \"API {}\" @1,2,3,4\ne2 edit \"\" = \"§\\\"¤\" @1,2,3,4\n",
                "key"
            ),
        ),
        ("yaml dq", format!("{k_pw}: \"§ ¤\"\n")),
        ("vb dbl", format!("{k_pw} = \"§\"\"¤\"\n")),
        (
            "csv dbl",
            format!("aws_access_key_id,{k_pw}\nx,\"§\"\"¤\"\n"),
        ),
        ("csv comma", format!("user,{k_pw}\nbob,\"§,¤\"\n")),
        ("space env", format!("{k_pwu}=§ ¤\n")),
        ("space ;kv", format!("{k_pwu}=§ x;ab=¤\n")),
        ("env ;kv", format!("{k_pwu}=§;ab=¤\n")),
        (
            "auth esc2",
            format!("{{\\\"{auth_h}\\\": \\\"Bearer §\\\\\\\"¤\\\"}}"),
        ),
        ("wrap cont", format!("{k_pwu}=§\\\n¤\n")),
        ("set q", format!("set \"{k_pwu}=§&¤\"\r\n")),
        ("paren sp", format!("{k_pwu}=(§) ¤\n")),
        ("sh-u sq esc", format!("{} -u 'bob:§'\\''¤' x\n", "curl")),
    ];
    for (name, tmpl) in &quote_forms {
        let mut partial = 0usize;
        let mut missed = 0usize;
        for _ in 0..400 {
            let a = format!("{}7", rng.gen_str(AN, 12));
            let b = format!("{}8", rng.gen_str(AN, 12));
            let text = tmpl.replace('§', &a).replace('¤', &b);
            let m = find_and_mask(&text, &opts);
            assert_valid_findings(&text, &m.findings);
            if has_8byte_leak(&a, &m.text) || has_8byte_leak(&b, &m.text) {
                if m.count == 0 {
                    missed += 1;
                } else {
                    partial += 1;
                }
            }
        }
        eprintln!("  M1/{name:<16} tested=400 partial={partial} missed={missed}");
        assert_eq!(partial, 0, "[T3/M1/{name}] partial leak");
        assert_eq!(missed, 0, "[T3/M1/{name}] missed");
    }

    // 3. H1: All 14 PEM layouts (0 partial, 0 missed).
    let b_hdr = format!("{}BEGIN RSA PRIVATE KEY{}", "-----", "-----");
    let e_hdr = format!("{}END RSA PRIVATE KEY{}", "-----", "-----");
    let pem_layouts: &[(&str, &str, bool, usize, usize)] = &[
        ("nl end", "\n", true, 1600, 37),
        ("nl noend last10", "\n", false, 1600, 10),
        ("nl noend last15", "\n", false, 1600, 15),
        ("crlf noend last14", "\r\n", false, 1600, 14),
        ("esc noend last14", "\\n", false, 1600, 14),
        ("space noend last14", " ", false, 1600, 14),
        ("big end", "\n", true, 40_000, 14),
        ("big crlf end", "\r\n", true, 40_000, 14),
        ("big esc end", "\\n", true, 40_000, 14),
        ("dblspace noend", "\n\n", false, 1600, 20),
        ("dblspace crlf noend", "\r\n\r\n", false, 1600, 20),
        ("big dblspace end", "\n\n", true, 40_000, 20),
        ("+ join noend", "\" +\n  \"", false, 1600, 14),
        ("indent noend", "\n      ", false, 1600, 14),
    ];
    for &(name, sep, has_end, total, last_len) in pem_layouts {
        let mut parts: Vec<String> = (0..total / 64).map(|_| rng.gen_str(B64, 64)).collect();
        parts.push(rng.gen_str(B64, last_len));
        let body = parts.join(sep);
        let end_part = if has_end {
            format!("{sep}{e_hdr}\n")
        } else {
            "\n".to_owned()
        };
        let doc = format!("x\n{b_hdr}{sep}{body}{end_part}tail\n");
        let m = find_and_mask(&doc, &opts);
        assert_valid_findings(&doc, &m.findings);
        let leaked = parts.iter().filter(|p| has_8byte_leak(p, &m.text)).count();
        assert_eq!(leaked, 0, "[T3/H1/{name}] leaked {leaked} parts");
    }

    // 4. H3 (whsec base64) + M3 (glued vendor boundaries) + L2 (joined tokens): 150 each, 0 partial/miss.
    let make_vendors = |r: &mut LocalRng| -> Vec<(&'static str, String)> {
        vec![
            ("ghp", format!("gh{}{}", "p_", r.gen_str(AN, 36))),
            (
                "pat",
                format!(
                    "github{}{}_{}",
                    "_pat_",
                    r.gen_str(AN, 22),
                    r.gen_str(AN, 59)
                ),
            ),
            ("glpat", format!("gl{}{}", "pat-", r.gen_str(B64U, 20))),
            (
                "glrout",
                format!(
                    "gl{}{}.01.{}",
                    "pat-",
                    r.gen_str(B64U, 27),
                    r.gen_str(AN, 9)
                ),
            ),
            (
                "xoxb",
                format!(
                    "xo{}{}-{}-{}",
                    "xb-",
                    r.gen_str(DIG, 11),
                    r.gen_str(DIG, 12),
                    r.gen_str(AN, 24)
                ),
            ),
            ("live", format!("sk{}{}", "_live_", r.gen_str(AN, 99))),
            ("aiza", format!("AI{}{}", "za", r.gen_str(B64U, 35))),
            ("proj", format!("sk{}{}", "-proj-", r.gen_str(B64U, 120))),
            ("ant", format!("sk{}{}", "-ant-api03-", r.gen_str(B64U, 95))),
            ("npm", format!("np{}{}", "m_", r.gen_str(AN, 36))),
            (
                "sg",
                format!("S{}{}.{}", "G.", r.gen_str(B64U, 22), r.gen_str(B64U, 43)),
            ),
            ("hf", format!("h{}{}", "f_", r.gen_str(AN, 34))),
            (
                "akia",
                format!("AK{}{}7{}", "IA", r.gen_str(B32, 8), r.gen_str(B32, 7)),
            ),
            (
                "jwt",
                format!(
                    "eyJ{}.eyJ{}.{}",
                    "hbGciOiJIUzI1NiJ9",
                    r.gen_str(AN, 40),
                    r.gen_str(B64U, 43)
                ),
            ),
            ("ya29", format!("ya{}{}", "29.a0", r.gen_str(B64U, 150))),
            ("gocspx", format!("GOC{}{}", "SPX-", r.gen_str(B64U, 28))),
            ("whsec", format!("wh{}{}", "sec_", r.gen_str(AN, 32))),
            ("whsec64", format!("wh{}{}A9", "sec_", r.gen_str(B64, 41))),
            (
                "entra",
                format!(
                    "{}8Q~{}",
                    r.gen_str(AN, 3),
                    r.gen_str(
                        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789~._-",
                        34
                    )
                ),
            ),
            ("bedrock", format!("AB{}{}=", "SK", r.gen_str(B64, 127))),
        ]
    };

    for ctx in ["§", "\\n§\\n", "%3D§", "\\u003d§", "_§_", "KEY_§", "§§"] {
        let mut partial = 0usize;
        let mut missed = 0usize;
        for _ in 0..100 {
            for (vname, v) in make_vendors(&mut rng) {
                // `AKIA...AKIA...` (40 uppercase chars glued without separator) is intentionally
                // rejected by the exact-20-char word boundary rule (`akia` in `§§`).
                if ctx == "§§" && vname == "akia" {
                    continue;
                }
                let text = ctx.replace('§', &v);
                let m = find_and_mask(&text, &opts);
                assert_valid_findings(&text, &m.findings);
                if has_8byte_leak(&v, &m.text) {
                    if m.count == 0 {
                        missed += 1;
                    } else {
                        partial += 1;
                    }
                }
            }
        }
        assert_eq!(partial, 0, "[T3/vendor ctx={ctx:?}] partial={partial}");
        assert_eq!(missed, 0, "[T3/vendor ctx={ctx:?}] missed={missed}");
    }
}

#[test]
fn t4_stress_199_lines_and_dynamic_repo_scan() {
    let opts = Options::new();
    let h40 = "3f786850e387550fdab836ed7e6dc881de23001b";
    let h64 = format!("{h40}9f86d081884c7d659a2feaa0");
    let pemb = format!("{}BEGIN PRIVATE KEY{}", "-----", "-----");
    let peme = format!("{}END PRIVATE KEY{}", "-----", "-----");
    let k_pw = format!("{}{}", "pass", "word");
    let k_pwt = format!("{}{}", "Pass", "word");

    // All 199 stress lines; synthetic placeholders and the 4 accepted Medium lines are assembled
    // at runtime so this test file contains zero detector-matching literals.
    let raw_lines: Vec<String> = vec![
        "Authorization: Approved on 12/03/2026 by the finance team".into(),
        "Authorization: See section 4.2 of the handbook".into(),
        "Authorization: Visa ending in 4242".into(),
        "Authorization: role-based (admin, editor, viewer)".into(),
        "authorization: string | undefined;".into(),
        "const authorization = await getHeader(req);".into(),
        "let authorization = new AuthorizationService(config);".into(),
        "Authorization: Bearer token is required (RFC 6750)".into(),
        "Authorization: Bearer tokens expire after 60 minutes.".into(),
        "Prior authorization: Not required for CPT 99213".into(),
        "\"authorization\": \"Bearer realm only\",".into(),
        "authorization = request.headers.get(\"Authorization\")".into(),
        format!("    uses: {}://alpine:3.19@sha256:{h64}", "docker"),
        format!("FROM {}://nginx:1.25.3@sha256:{h64}", "docker"),
        "GET http://localhost:${PORT}/@fs/home/me/app.ts".into(),
        "GET http://localhost:5173/@vite/client 200 in 4 ms".into(),
        "https://www.npmjs.com/package/@types/node".into(),
        "git clone ssh://git@github.example:22/org/repo.git".into(),
        "https://maps.example.com/@51.5,-0.12,15z".into(),
        format!("const privateKeyPemHeader = \"{pemb}\";\nconst privateKeyPemFooter = \"{peme}\";"),
        format!(
            "if (!pem.includes(\"{pemb}\")) {{\n  throw new InvalidPrivateKeyError(\"bad header\");\n}}\nif (!pem.includes(\"{peme}\")) {{ return; }}"
        ),
        format!("{pemb}\n...\n{peme}"),
        format!("The file starts with {pemb} and ends with {peme}."),
        format!("commit {h40}"),
        "Merge pull request #4821 from org/fix-token-refresh".into(),
        "index 3f78685..9f86d08 100644".into(),
        format!("sha256:{h64}  target/release/app"),
        "e4 btn \"Save password\" @10,20,80,24".into(),
        "e5 chk \"Remember password\" [x] @10,20,80,24".into(),
        "e6 lnk \"Forgot password?\" @10,20,80,24".into(),
        "e7 cmb \"Token expiry\" = \"30 days\" @10,20,80,24".into(),
        "e8 txt \"Password must contain 8 characters, one number\" @10,20,80,24".into(),
        "e9 edit \"Search\" = \"how to reset password in windows 11\" @10,20,80,24".into(),
        "e10 tab \"API keys\" @1,2,3,4\ne11 tab \"Webhooks v2\" @1,2,3,4".into(),
        "e12 txt \"Password\" @1,2,3,4\ne13 btn \"Sign-In with SSO2\" @1,2,3,4".into(),
        "e14 txt \"Access token\" @1,2,3,4\ne15 txt \"Created 2026-11-02\" @1,2,3,4".into(),
        "e16 edit \"Secret name\" = \"prod/db-main-01\" @1,2,3,4".into(),
        "e17 txt \"Session\" = \"Session 4 of 12\" @1,2,3,4".into(),
        "e18 itm \"Cookie policy\" = \"Updated March 2026\" @1,2,3,4".into(),
        "e19 edit \"Session title\" = \"Planning Q3 2026\" @1,2,3,4".into(),
        "Session: Tuesday 14:00-15:30, Room B12".into(),
        "Session: 2nd floor, Hall 3".into(),
        "session: main-window-2".into(),
        "Session ID: 42".into(),
        "session=desktop-1 state=active".into(),
        "Pass: 128, Fail: 3, Skip: 12".into(),
        "pass: 53 tests in 1.24s".into(),
        "Tests pass: 1204/1204".into(),
        "First pass: 3 warnings".into(),
        "Boarding pass: Gate B22 seat 14C".into(),
        "pass=1 fail=0".into(),
        "Signature: fn(&str, usize) -> Option<u32>".into(),
        "signature: \"(a: number, b: number) => number\"".into(),
        "Signature: John A. Smith, 12 March 2026".into(),
        "sig: Vec<u8>,".into(),
        "Cookie: accepted all categories on 2026-01-02".into(),
        "Secret: the 3 rules of good soup".into(),
        "Token count: 128,000".into(),
        "token_budget: 200k".into(),
        "tokens_per_second = 84.21".into(),
        "max_output_tokens: 8192".into(),
        "input token: 1.2M".into(),
        "token: \"Bearer\",".into(),
        "token = lexer.next_token2()".into(),
        "let token = tokens[idx + 1];".into(),
        "let token = self.tokens[self.pos + 1];".into(),
        "const token = await fetchToken({ retries: 3 });".into(),
        "token = parser.expect(TokenKind::Ident, 3)?;".into(),
        "self.auth = Auth0Client(domain, 3)".into(),
        "auth: OAuth2 with PKCE".into(),
        format!("{}: basic-auth-v2", "auth"),
        format!("{} = (\"user\", 1)", "auth"),
        "auth: { type: \"oauth2\", flow: \"pkce\" },".into(),
        "auth_url = https://login.example.com/oauth2/authorize".into(),
        "oauth: enabled since v2.3".into(),
        "password = get_password(prompt=\"Enter: \", retries=3)".into(),
        "password = os.environ.get(\"DB_PASS\", None)".into(),
        "password: z.string().min(8).max(64),".into(),
        "password: Joi.string().min(3).required(),".into(),
        "password: Yup.string().min(8, \"Too short\"),".into(),
        "password: { type: String, required: true, minlength: 8 },".into(),
        "password: faker.internet.password(12),".into(),
        "password: str = Field(min_length=8)".into(),
        "password VARCHAR(255) NOT NULL,".into(),
        format!(
            "\"{}\": [\"The {} must be at least 8 characters.\"]",
            k_pw, k_pw
        ),
        "\"password\": \"Password must be at least 8 characters\"".into(),
        "\"password.tooShort\": \"Use 8 or more characters\"".into(),
        "\"passwordHint\": \"Use 8+ characters with a mix of letters\"".into(),
        "\"password_help\": \"Choose a strong password (8+ characters)\"".into(),
        "\"password\": \"Kennwort eingeben\"".into(),
        "\"password\": \"パスワード\"".into(),
        "\"password\": \"Введите пароль\"".into(),
        "\"password\": \"Passwort ändern\"".into(),
        "\"token_help\": \"Paste the token from Settings > Developer 2\"".into(),
        "\"secret\": \"Geheimer Schlüssel 1\"".into(),
        "\"apiKey\": \"API-Schlüssel (32 Zeichen)\"".into(),
        format!("pass{}: hunting for lost keys since 1999", "word"),
        "Password last changed: 12 days ago".into(),
        "Password strength: Strong (4/5)".into(),
        "Password length: 16".into(),
        "Password rules: 8-64 characters".into(),
        "Password - last used 3 days ago".into(),
        "password reset link sent at 14:02:11".into(),
        "private_key_path = \"/etc/ssl/private/server.key\"".into(),
        "private_key: ./certs/dev.pem".into(),
        "secretKeyRef: { name: app-secrets, key: db-url }".into(),
        "secretName: app-tls-2026".into(),
        "secret/app-tls created".into(),
        "api_key_id: 12345".into(),
        "primary_key: user_id".into(),
        format!("public_key = \"{h40}\""),
        "foreign key: orders_ibfk_1".into(),
        "key: \"ArrowDown\", code: \"F12\"".into(),
        "encryption_key_size=256".into(),
        "session_timeout=3600".into(),
        "session_store: redis-cluster-01".into(),
        "PasswordAuthentication no".into(),
        "password=<redacted>".into(),
        "credentials: \"same-origin\"".into(),
        "credentials: 'include',".into(),
        "fetch(url, { credentials: \"same-origin\", cache: \"no-store2\" })".into(),
        "aws_secret_name = \"prod/app-config-2\"".into(),
        "\"tokenizer_class\": \"GPT2Tokenizer\"".into(),
        "\"eos_token\": \"<|im_end|>\",".into(),
        "\"bos_token\": \"<|begin_of_text|>\",".into(),
        "\"pad_token_id\": 128001".into(),
        "\"unk_token\": \"[UNK]\", \"sep_token\": \"[SEP]\"".into(),
        "\"mask_token\": \"<mask_1>\"".into(),
        "csrf_token = form.csrf_token2".into(),
        "next_token: \"page-2\"".into(),
        "nextPageToken: \"CAUQAA\"".into(),
        "\"continuation_token\": null".into(),
        "design token: --color-bg-2".into(),
        "token: spacing-4".into(),
        "<Token>Identifier1</Token>".into(),
        "<input type=\"password\" value=\"\" placeholder=\"8+ characters\">".into(),
        "<input type=\"password\" name=\"password\" autocomplete=\"current-password\">".into(),
        "<label for=\"password\">Password (min 8)</label>".into(),
        ".password-field:hover { color: #334155; }".into(),
        ".btn-pass:nth-child(2n+1) { margin: 0 }".into(),
        "--token-color-comment: #6a737d".into(),
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk".into(),
        "550e8400-e29b-41d4-a716-446655440000".into(),
        "correlation-id: 550e8400-e29b-41d4-a716-446655440000".into(),
        "trace_id=4bf92f3577b34da6a3ce929d0e0e4736 span_id=00f067aa0ba902b7".into(),
        format!("session_{}=550e8400-e29b-41d4-a716-446655440000", "id"),
        "Set PASSWORD_STORE_DIR=~/.password-store".into(),
        "C:\\Users\\me\\AppData\\Local\\Tokens\\cache_v2.bin".into(),
        "error[E0308]: mismatched types --> src/token.rs:14:9".into(),
        "warning: unused variable: token2".into(),
        "2026-12-28T10:11:12Z INFO auth: user 42 logged in from 10.0.0.4".into(),
        "[auth] token refresh scheduled in 3540s".into(),
        "auth.service: Succeeded in 4.2s".into(),
        "sshd[1204]: pam_unix(sshd:auth): authentication failure; uid=0".into(),
        "Dec 28 10:11:12 host sudo: pam_unix(sudo:session): session opened for user root(uid=0)"
            .into(),
        "systemd[1]: Started Session 42 of User t3.".into(),
        "fn mask(token: &str, n: usize) -> String {".into(),
        "fn verify(password: &[u8; 32], salt: [u8; 16]) -> bool".into(),
        "def login(user: str, password: str = \"\", retries: int = 3):".into(),
        "public string Password { get; set; }".into(),
        "SELECT id, password_hash FROM users WHERE token = $1".into(),
        format!("UPDATE users SET {k_pw} = ? WHERE id = 7"),
        "grep -rn \"password=\" src | head -20".into(),
        "Compass: 270 degrees west".into(),
        "bypass: rule-17 matched".into(),
        "Passenger: 2 adults, 1 child".into(),
        "passport: P1234567".into(),
        "Secretary: Room 204b".into(),
        "The secret: use 2 cups of flour".into(),
        "Author: Jane Doe 2026".into(),
        "Key features: 4K, HDR10".into(),
        "Hotkey: Ctrl+Shift+F12".into(),
        "shortcut key = \"Ctrl+Alt+P\"".into(),
        format!("Wi-Fi pass{}: ask at desk 3", "word"),
        format!("PIN / {k_pwt}: see page 4"),
        "Auth: 2FA required".into(),
        "Auth\tEnabled2".into(),
        "Token\tExpires 2026".into(),
        "Session\tRoom12-B".into(),
        "Password\tLastChanged3d".into(),
        "API key\tCreated-2026-01-02".into(),
        "Secret\t3 versions".into(),
        "Password\nSign-in-2".into(),
        "Session\n2026-Q3-planning".into(),
        "Token\nName-1".into(),
        "Cookie\n_ga_session2".into(),
        "Session\nhttps://example.com/s/2026".into(),
        "- name: session-store-2\n  image: redis:7.2".into(),
        "- name: auth-proxy\n  value: http-1".into(),
        "kubectl get secret app-tls-2 -o yaml".into(),
        "tls_key_exchange: X25519".into(),
        "\"signature\": \"sha256 with RSA\"".into(),
        "Signature: valid (RSA 4096)".into(),
        "credential_helper = store --file ~/.x2".into(),
        "sid: S-1-5-21-1004336348-1177238915-682003330-512".into(),
        "SID = 1042".into(),
        "ORACLE_SID=ORCL19C".into(),
        "cookie: \"theme=dark2\"".into(),
        "pw: 12px".into(),
    ];
    assert_eq!(raw_lines.len(), 199);

    let mut stress_high = Vec::new();
    let mut stress_med = Vec::new();
    let mut stress199_removed_bytes = 0usize;
    for (idx, line) in raw_lines.iter().enumerate() {
        for f in find_secrets(line, &opts) {
            if f.confidence == Confidence::High {
                stress_high.push((idx + 1, f.kind, line.clone()));
            } else {
                stress199_removed_bytes += f.end - f.start;
                stress_med.push((idx + 1, f.kind, line.clone()));
            }
        }
    }
    eprintln!(
        "[T4-stress199] lines={} high={} medium={} removed_bytes={stress199_removed_bytes}",
        raw_lines.len(),
        stress_high.len(),
        stress_med.len()
    );
    for (ln, kind, text) in &stress_med {
        eprintln!("  [T4-stress199-med] #{ln:3} {kind} | {text:?}");
    }
    assert!(
        stress_high.is_empty(),
        "expected 0 High findings on 199 stress lines: {stress_high:#?}"
    );
    assert!(
        stress_med.len() <= 6,
        "expected <= 6 Medium findings on 199 stress lines, got {}",
        stress_med.len()
    );
    assert_eq!(
        stress_med.len(),
        5,
        "exact accepted Medium set changed: {stress_med:#?}"
    );

    // Dynamic repository scan over all *.rs, *.md, *.toml, *.ps1, *.iss files in this checkout
    // (excluding crates/screenz-core/src/secrets and crates/screenz-core/tests/secrets_*).
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root");
    let mut repo_files = Vec::new();
    collect_repo_scan_files(repo_root, repo_root, &mut repo_files);
    repo_files.sort();
    assert!(!repo_files.is_empty(), "repo scan found no files");

    let mut repo_high = Vec::new();
    let mut repo_med = Vec::new();
    let mut repo_removed_bytes = 0usize;
    for path in &repo_files {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        let rel = path.strip_prefix(repo_root).unwrap_or(path);
        for f in find_secrets(&content, &opts) {
            let line_no = content[..f.start].bytes().filter(|&b| b == b'\n').count() + 1;
            let loc = format!("{}:{line_no}", rel.display());
            if f.confidence == Confidence::High {
                repo_high.push((loc, f.kind));
            } else {
                repo_removed_bytes += f.end - f.start;
                repo_med.push((loc, f.kind));
            }
        }
    }
    eprintln!(
        "[T4-repo] files={} high={} medium={} removed_bytes={repo_removed_bytes}",
        repo_files.len(),
        repo_high.len(),
        repo_med.len()
    );
    for (loc, kind) in &repo_med {
        eprintln!("  [T4-repo-med] {loc} {kind}");
    }
    assert!(
        repo_high.is_empty(),
        "expected 0 High findings across repository checkout: {repo_high:#?}"
    );
    assert!(
        repo_med.len() <= 25,
        "expected <= 25 Medium findings across repository checkout, got {}",
        repo_med.len()
    );
}

fn collect_repo_scan_files(
    root: &std::path::Path,
    dir: &std::path::Path,
    out: &mut Vec<std::path::PathBuf>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if matches!(name.as_ref(), ".git" | "target" | "node_modules") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
            if rel.starts_with("crates/screenz-core/src/secrets") {
                continue;
            }
            collect_repo_scan_files(root, &path, out);
        } else {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
            if rel.starts_with("crates/screenz-core/tests/secrets_") {
                continue;
            }
            if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("rs" | "md" | "toml" | "ps1" | "iss")
            ) {
                out.push(path);
            }
        }
    }
}

/// X2: 1,500 random 24-char values (letters, digits, 27 symbols) across all C2-2, C2-3,
/// C2-4, C2-7, C2-8, and three colon-prefixed assignment forms, plus D2 PEM C2-6 layouts
/// and D3 L2 joined AWS key IDs. Asserts 0 partial masks on every form and < 2% missed.
#[test]
fn x2_partial_mask_c2_forms_1500_each() {
    struct LocalRng(u64);
    impl LocalRng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn pick(&mut self, alpha: &[u8]) -> u8 {
            alpha[(self.next() as usize) % alpha.len()]
        }
        fn gen_secret(&mut self, len: usize, alpha: &[u8]) -> String {
            loop {
                let mut s = String::with_capacity(len);
                for _ in 0..len {
                    s.push(self.pick(alpha) as char);
                }
                if s.bytes().any(|b| b.is_ascii_digit())
                    && s.bytes().any(|b| b.is_ascii_uppercase())
                    && s.bytes().any(|b| b.is_ascii_lowercase())
                {
                    return s;
                }
            }
        }
    }

    const SYM27_ALL: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%^&*-_+.,:;?/()[]{}<>=~|'\"`\\";
    const SYM27: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%^&*-_+.,:;?/()[]{}<>=~|";
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

    fn esc(v: &str, chars: &str) -> String {
        let mut o = String::with_capacity(v.len() + 8);
        for c in v.chars() {
            if chars.contains(c) {
                o.push('\\');
            }
            o.push(c);
        }
        o
    }

    let opts = Options::new();
    let mut rng = LocalRng(0xCAFE_BABE_1337_4242);

    let k_pw = format!("{}{}", "pass", "word");
    let k_pwu = format!("DB_{}{}", "PASS", "WORD");
    let k_pwt = format!("{}{}", "Pass", "word");
    let k_ak = format!("{}_{}", "api", "key");
    let k_dbp = format!("db{}{}", "Pass", "word");

    type Builder = Box<dyn Fn(&str) -> (String, String)>;
    let forms: Vec<(&str, &[u8], Builder)> = vec![
        // C2-2: \' in single quotes and escaped backtick in JS template
        (
            "C2-2 py sq esc line",
            SYM27_ALL,
            Box::new({
                let k = k_pw.clone();
                move |v| {
                    let e = esc(v, "\\'");
                    (format!("{k} = '{e}'\n"), e)
                }
            }),
        ),
        (
            "C2-2 py sq esc call",
            SYM27_ALL,
            Box::new({
                let k = k_pw.clone();
                move |v| {
                    let e = esc(v, "\\'");
                    (
                        format!("    conn.connect(user='bob', {k}='{e}', port=1)\n"),
                        e,
                    )
                }
            }),
        ),
        (
            "C2-2 js obj sq",
            SYM27_ALL,
            Box::new({
                let k = k_pw.clone();
                move |v| {
                    let e = esc(v, "\\'");
                    (format!("const c = {{ user: 'bob', {k}: '{e}' }};\n"), e)
                }
            }),
        ),
        (
            "C2-2 php arrow sq",
            SYM27_ALL,
            Box::new({
                let k = k_pw.clone();
                move |v| {
                    let e = esc(v, "\\'");
                    (format!("    '{k}' => '{e}',\n"), e)
                }
            }),
        ),
        (
            "C2-2 js const sq",
            SYM27_ALL,
            Box::new({
                let k = k_dbp.clone();
                move |v| {
                    let e = esc(v, "\\'");
                    (format!("const {k} = '{e}';\n"), e)
                }
            }),
        ),
        (
            "C2-2 sq esc apikey",
            SYM27_ALL,
            Box::new({
                let k = k_ak.clone();
                move |v| {
                    let e = esc(v, "\\'");
                    (format!("{k}: '{e}',\n"), e)
                }
            }),
        ),
        (
            "C2-2 js template",
            SYM27_ALL,
            Box::new({
                let k = k_dbp.clone();
                move |v| {
                    let e = esc(v, "\\`$");
                    (format!("const {k} = `{e}`;\n"), e)
                }
            }),
        ),
        // C2-3: '\'' inside outer double/single quotes (bash -c, ssh, docker -e, agent row)
        (
            "C2-3 bash -c dq sq",
            SYM27_ALL,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    let e = v.replace('"', "").replace('\'', "'\\''");
                    (format!("bash -c \"export {k}='{e}'; run\"\n"), e)
                }
            }),
        ),
        (
            "C2-3 ssh dq flag sq",
            SYM27_ALL,
            Box::new({
                let k = k_pw.clone();
                move |v| {
                    let e = v.replace('"', "").replace('\'', "'\\''");
                    (format!("ssh host \"tool --{k} '{e}' run\"\n"), e)
                }
            }),
        ),
        (
            "C2-3 docker -e sq",
            SYM27_ALL,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    let e = v.replace('\'', "'\\''");
                    (format!("docker run -e '{k}={e}' img\n"), e)
                }
            }),
        ),
        (
            "C2-3 agent cmd sq",
            SYM27_ALL,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    let e = esc(&v.replace('\'', "'\\''"), "\\\"");
                    (
                        format!("e5 edit \"Cmd\" = \"{k}='{e}' ./run\" @1,2,3,4\n"),
                        e,
                    )
                }
            }),
        ),
        // C2-4: misleading openers before name (users', '90s, 24", :(, $(, {, paren, bracket)
        (
            "C2-4 apos users'",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    (
                        format!("The users' host needs {k}={v} to start\n"),
                        v.to_string(),
                    )
                }
            }),
        ),
        (
            "C2-4 apos '90s",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    (
                        format!("In the '90s style {k}={v} is shown\n"),
                        v.to_string(),
                    )
                }
            }),
        ),
        (
            "C2-4 inch 24\"",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    (
                        format!("On the 24\" screen {k}={v} is shown\n"),
                        v.to_string(),
                    )
                }
            }),
        ),
        (
            "C2-4 smiley :(",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| (format!("Not good :( {k}={v} is shown\n"), v.to_string())
            }),
        ),
        (
            "C2-4 sh subshell $(",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| (format!("$({k}={v} cmd)\n"), v.to_string())
            }),
        ),
        (
            "C2-4 open brace {",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| (format!("if ok {{ {k}={v}\n"), v.to_string())
            }),
        ),
        (
            "C2-4 open paren",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    (
                        format!("Note (see page 3: {k}={v} is shown\n"),
                        v.to_string(),
                    )
                }
            }),
        ),
        (
            "C2-4 open bracket",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| (format!("[12:04 {k}={v} is shown\n"), v.to_string())
            }),
        ),
        // C2-7: unquoted value starting with quote + same quote later
        (
            "C2-7 env raw q",
            SYM27_ALL,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    let s = format!("'{}'{}", &v[..12], &v[12..]);
                    (format!("{k}={s}\n"), s)
                }
            }),
        ),
        (
            "C2-7 inline raw dq",
            SYM27_ALL,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    let s = format!("\"{}\"x{}", &v[..12], &v[12..]);
                    (format!("ran with {k}={s} ok\n"), s)
                }
            }),
        ),
        (
            "C2-7 inline raw SY",
            SYM27_ALL,
            Box::new({
                let k = k_pwu.clone();
                move |v| (format!("ran with {k}={v} ok\n"), v.to_string())
            }),
        ),
        // C2-8: escaped quote followed by delimiter (PS `"), connstr '';, CSV "",)
        (
            "C2-8 ps dq backtick",
            SYM27_ALL,
            Box::new({
                let k = k_pwt.clone();
                move |v| {
                    let raw = format!("{}\"){}", &v[..12], &v[12..]);
                    let e = raw
                        .replace('`', "``")
                        .replace('"', "`\"")
                        .replace('$', "`$");
                    (format!("${k} = \"{e}\"\n"), e)
                }
            }),
        ),
        (
            "C2-8 connstr sq",
            SYM27_ALL,
            Box::new({
                let k = k_pwt.clone();
                move |v| {
                    let raw = format!("{}';{}", &v[..12], &v[12..]);
                    let e = raw.replace('"', "").replace('\'', "''");
                    (format!("cs = \"Server=x;Uid=b;{k}='{e}';Database=y\"\n"), e)
                }
            }),
        ),
        (
            "C2-8 csv dbl",
            SYM27_ALL,
            Box::new({
                let k = k_pw.clone();
                move |v| {
                    let raw = format!("{}\",{}", &v[..12], &v[12..]);
                    let e = raw.replace('"', "\"\"");
                    (format!("user,{k}\nbob,\"{e}\"\n"), e)
                }
            }),
        ),
        // Three colon-prefixed assignment forms ("outside this diff")
        (
            "colon note: NAME=",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| (format!("note: {k}={v}\n"), v.to_string())
            }),
        ),
        (
            "colon 12:04 NAME=",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| (format!("12:04 {k}={v} x\n"), v.to_string())
            }),
        ),
        (
            "colon agent Run:",
            SYM27,
            Box::new({
                let k = k_pwu.clone();
                move |v| {
                    let e = esc(v, "\\\"");
                    (format!("e5 txt \"Run: {k}={e}\" @1,2,3,4\n"), e)
                }
            }),
        ),
    ];

    eprintln!("[X2-forms] 1500 random 24-char values (alnum+27sym) per form:");
    for (name, alpha, build) in &forms {
        let mut partial = 0usize;
        let mut missed = 0usize;
        let mut first_partial = String::new();
        let mut missed_samples: Vec<String> = Vec::new();
        let tested = 1500usize;
        for _ in 0..tested {
            let v = rng.gen_secret(24, alpha);
            let (input, planted) = build(&v);
            let m = find_and_mask(&input, &opts);
            if m.findings.is_empty() {
                missed += 1;
                if missed_samples.len() < 8 {
                    missed_samples.push(input.clone());
                }
            } else if has_8byte_leak(&planted, &m.text) {
                partial += 1;
                if first_partial.is_empty() {
                    first_partial = format!("input={input:?} -> masked={:?}", m.text);
                }
            }
        }
        let miss_pct = (missed as f64) * 100.0 / (tested as f64);
        eprintln!(
            "  {name:<22} tested={tested} partial={partial} missed={missed} ({miss_pct:.2}%)"
        );
        assert_eq!(
            partial, 0,
            "[X2/{name}] partial mask detected ({partial}/{tested}): {first_partial}"
        );
        assert!(
            missed < 30,
            "[X2/{name}] missed {missed}/{tested} ({miss_pct:.2}% >= 2%): {missed_samples:?}"
        );
    }

    // D2 PEM C2-6 layouts: linenum, box, hash, star, comment, md quote, diff+/-, dq/sq joins
    // across last-line lengths 9, 14, 22, both with and without END.
    let pem_b = format!("-----{} RSA PRIVATE KEY-----", "BEGIN");
    let pem_e = format!("-----{} RSA PRIVATE KEY-----", "END");
    let pem_layouts: [(&str, &str, &str); 13] = [
        ("plain", "", ""),
        ("linenum", "", ""),
        ("box", "│ ", " │"),
        ("hash", "# ", ""),
        ("star", " * ", ""),
        ("comment", "// ", ""),
        ("md quote", "> ", ""),
        ("diff+", "+", ""),
        ("diff-", "-", ""),
        ("dq nl", "\"", "\\n\""),
        ("dq nl plus", "\"", "\\n\" +"),
        ("dq nl bs", "'", "\\n' \\"),
        ("sq comma", "'", "',"),
    ];
    for (lname, pf, sf) in pem_layouts {
        for last_len in [9usize, 14, 22] {
            for with_end in [false, true] {
                let mut parts: Vec<String> = (0..12).map(|_| rng.gen_secret(64, B64)).collect();
                parts.push(rng.gen_secret(last_len, B64));
                let mut t = format!("x\n{pf}{pem_b}{sf}\n");
                for (i, part) in parts.iter().enumerate() {
                    let q = if lname == "linenum" {
                        format!("{} ", i + 12)
                    } else {
                        pf.to_string()
                    };
                    t.push_str(&format!("{q}{part}{sf}\n"));
                }
                if with_end {
                    t.push_str(&format!("{pf}{pem_e}{sf}\n"));
                }
                t.push_str("tail words here\n");
                let m = find_and_mask(&t, &opts);
                for (pi, part) in parts.iter().enumerate() {
                    assert!(
                        !has_8byte_leak(part, &m.text),
                        "[X2/PEM {lname} last={last_len} end={with_end}] leaked body line #{pi}: {:?}",
                        m.text
                    );
                }
            }
        }
    }

    // D3 L2: two directly joined AWS key IDs -> ONE finding covering the full 40-char run.
    let mut joined_aws_partial = 0usize;
    let mut joined_aws_missed = 0usize;
    for _ in 0..200 {
        let gen_akia = |rng: &mut LocalRng| -> String {
            loop {
                let mut s = format!("{}{}", "AK", "IA");
                for _ in 0..16 {
                    s.push(rng.pick(B32) as char);
                }
                if s[4..].bytes().any(|b| b.is_ascii_digit()) {
                    return s;
                }
            }
        };
        let a = gen_akia(&mut rng);
        let b = gen_akia(&mut rng);
        let joined = format!("{a}{b}");
        let sample = format!("keys {joined} end");
        let m = find_and_mask(&sample, &opts);
        if m.findings.is_empty() {
            joined_aws_missed += 1;
        } else if has_8byte_leak(&joined, &m.text) {
            joined_aws_partial += 1;
        }
        assert_eq!(m.text, "keys [secret:aws_access_key_id] end");
    }
    assert_eq!(joined_aws_partial, 0);
    assert_eq!(joined_aws_missed, 0);
}

/// X4: Second stress corpus (181 lines close to detector words): asserts 0 High,
/// Medium <= 20, and prints every remaining Medium finding and total non-secret bytes removed.
#[test]
fn x4_second_stress_181_lines_and_removed_bytes() {
    let opts = Options::new();
    let encoded: &[&str] = &[
        "e3 txt \"{PW}\" @10,20,80,16¶e4 edit \"\" @100,20,200,24¶e5 btn \"Sign in\" @100,60,80,24",
        "e3 txt \"{PW}: at least 12 characters, one number\" @10,20,300,16",
        "e7 txt \"Your {pw} was changed on 12 March 2026\" @1,2,3,4",
        "e7 txt \"{PW} last changed: 14 days ago\" @1,2,3,4",
        "e7 lnk \"Forgot {pw}?\" @1,2,3,4",
        "e9 chk \"Show {pw}\" @1,2,3,4",
        "e2 txt \"{PW}: hidden\" @1,2,3,4",
        "e2 txt \"{PW}: not set\" @1,2,3,4",
        "e2 txt \"{PW}: set by your administrator\" @1,2,3,4",
        "e2 txt \"{PW}: must include a capital letter and a symbol\" @1,2,3,4",
        "e2 edit \"{PW}\" = \"\" @1,2,3,4",
        "e2 edit \"{PW}\" = \"••••••••\" @1,2,3,4",
        "e2 edit \"{PW}\" = \"********\" @1,2,3,4",
        "e2 txt \"{TK}: valid until 2027-01-04 10:22\" @1,2,3,4",
        "e2 txt \"{SES}: started 10:22, idle 4 min\" @1,2,3,4",
        "e2 txt \"{SEC}: rotated 3 days ago by the build system\" @1,2,3,4",
        "e2 txt \"{AK}: last used 2 hours ago from 10.0.0.4\" @1,2,3,4",
        "{PW}: choose something you do not use anywhere else",
        "{PW}: the one from the letter we sent you last week",
        "{PW}: same as for the VPN",
        "{PW}: see the note on the fridge",
        "{PW}: case sensitive",
        "{PW}: 8 to 64 characters",
        "{PW}: ask Maria or Tom in room 214",
        "{PW}: required, minimum 12 characters",
        "{PW}: This field is required.",
        "{PW}: Enter the {pw} for the selected account",
        "{PW}: Incorrect {pw}. Try again.",
        "{PW}: weak - add numbers and symbols",
        "{PW}: strong",
        "{PW}: updated successfully",
        "{PW}: expired 3 days ago",
        "{PW}: you can change it in Settings > Accounts",
        "{PW}: leave empty to keep the current one",
        "{PW} policy: 12 characters, 1 digit",
        "- {PW}: used for login on the web page and in the app",
        "- {pw}: string, required",
        "- {pw}: the user {pw} (string)",
        "- {pw}: optional, defaults to the value in config.toml",
        "- {pw}: (string) the {pw} for the account",
        "> {pw}: I think we should not store this at all",
        "{pw}: str - the {pw} in plain text",
        "{pw}: string // plain text {pw} from the form",
        "{pw}: String, // hashed before storage",
        "{pw}: Option<String>,",
        "{pw}: z.string().min(8).max(64),",
        "{pw}: varchar(255) not null",
        "{pw}: \"{PW} must have 8 characters\",",
        "{pw}: { type: \"string\", minLength: 8 }",
        "| {pw} | string | The {pw} for the account |",
        "| {PW} | Must be 12+ characters | Yes |",
        "| {pw}: | the account {pw}, see section 4.2 |",
        "| {tk} | string | {TK} returned by /login |",
        "{PWS}: 3 weak, 2 reused, 1 leaked",
        "{PP}: a sentence of five words or more",
        "{PP}: leave blank for none",
        "Enter {pp} for key '/home/me/.ssh/id_ed25519':",
        "me@host's {pw}:",
        "[sudo] {pw} for me:",
        "Wi-Fi {pw}: printed on the router label",
        "Wi-Fi {pw}: on the back of the card",
        "Guest Wi-Fi {pw}: valid 24 hours",
        "{pw} = input(\"{PW}: \")",
        "{pw} = getpass.getpass(\"Enter {pw}: \")",
        "{pw} = request.form[\"{pw}\"]",
        "{pw} = data.get(\"{pw}\", \"\")",
        "{pw} = kwargs.pop(\"{pw}\", None)",
        "{pw} = os.environ.get(\"DB_{PWU}\")",
        "{pw} = prompt_user_for_{pw}(user, retries=3)",
        "{pw} = args.{pw} or config.{pw}",
        "{pw} = user.{pw} if user else None",
        "{pw} = document.getElementById(\"pw\").value;",
        "{pw} = $(\"#{pw}\").val();",
        "{pw} = await read{PW}({ prompt: \"{PW}\", mask: \"*\" });",
        "{pw} = generate(16, symbols=True)",
        "{pw} = hash_{pw}({pw}, salt)",
        "{pw} = \"\" # filled in later",
        "{pw} = match &self.{pw} { Some(p) => p, None => return }",
        "{pw} = lines[2].strip()",
        "{pw} = self.{pw}_input.text()",
        "{pw} = \"x\" * 8",
        "{pw} = config['db']['{pw}']",
        "{pw} = f\"{prefix}-{suffix}\"",
        "{pw} = ${DB_{PWU}:-default}",
        "{pw} = $(cat /run/{sec}s/db)",
        "{pw}=$(pass show work/db | head -n1)",
        "export DB_{PWU}=\"$(aws ssm get-parameter --name db)\"",
        "let {tk} = self.next_{tk}()?;",
        "let {tk} = match lexer.peek() { Some(t) => t, None => break };",
        "const {tk} = req.headers[\"x-{tk}\"] ?? \"\";",
        "const {tk} = jwt.sign({ id: user.id }, {sec}, { expiresIn: \"1h\" });",
        "{tk} = {tks}[i + 1]",
        "{tk} = {sec}s.{tk}_urlsafe(32)",
        "{tk}: Annotated[str, Depends(o{at}2_scheme)]",
        "def login(user: str, {pw}: str = \"\", retries: int = 3) -> bool:",
        "def f({tk}: {TK}, {sec}: bytes | None = None):",
        "fn login(user: &str, {pw}: &str, timeout: Duration) -> Result<()>",
        "function login(user: string, {pw}: string): Promise<void>",
        "if ({pw} === confirm{PW}) return true;",
        "if {pw} != stored_{pw}: raise ValueError(\"bad {pw}\")",
        "The {pw}: a short history of a bad idea",
        "We store the {pw}, the {tk} and the {ses} id in the keychain.",
        "Set the {pw} to something long, for example four random words.",
        "How do I reset my {pw}? Open Settings, then Accounts, then Security.",
        "Error: {pw} {at}entication failed for user \"app\" (SQLSTATE 28P01)",
        "error: invalid {pw}: expected 12 characters, got 8",
        "Access denied for user 'root'@'localhost' (using {pw}: YES)",
        "Failed {pw} for invalid user admin from 10.0.0.4 port 51234 ssh2",
        "login: user=bob {pw}=<redacted> status=401",
        "login: user=bob {pw}=[FILTERED] status=401",
        "login: user=bob {pw}=*** status=401",
        "POST /login 401 12ms {tk}=missing",
        "{at}: provider=github status=ok user=octo",
        "{at}: using keyring backend {SEC}Service",
        "{ses}: resumed after 14 s, 3 panes",
        "{sec}: \"stringData is write-only\"",
        "{sec}Name: my-app-tls-2026",
        "{sec}KeyRef: { name: db, key: {pw} }",
        "{tk}izer: cl100k_base",
        "max_{tks}: 4096",
        "{TKS}: 12,450 in / 1,204 out",
        "Total {tks}: 13654 (cache read 8000)",
        "{CRS}: stored in Windows {CR} Manager",
        "{CR}: Kerberos ticket, expires 18:00",
        "{CK}: this site uses {cks} to improve your visit",
        "{CKS}: 14 blocked, 2 allowed",
        "{CK} settings: Strictly necessary only (2)",
        "{SIG}: Jane Q. Public, Director",
        "{SIG}: valid (RSA-2048, SHA-256)",
        "{AU}: required for all endpoints",
        "{AU}: {BR} <{tk}>",
        "{AU}: {BR} YOUR_API_KEY",
        "{AU}: {BS} dXNlcjpwYXNz is sent on each request",
        "{AU}: Role-based access, 3 roles",
        "{AU}: {BR} {at}entication is described in RFC 6750",
        "See https://example.com/docs/{at}#{pw} for details",
        "git clone https://github.com/user/repo.git",
        "git clone git@github.com:user/repo.git",
        "curl -u user:{pw} https://api.example.com/v1",
        "{CL} -u \"$USER:$PASS\" https://api.example.com/v1",
        "docker login -u me -p \"${TKU}\" registry.example.com",
        "docker login --{pw}-stdin registry.example.com",
        "mysql -u root -p mydb < dump.sql",
        "ssh -p 2222 me@host",
        "tool --{tk}-file ~/.config/{tk} --verbose",
        "tool --{pw}-file /run/{sec}s/pw",
        "gh {at} login --with-{tk} < {tk}.txt",
        "Usage: tool --{pw} {PWU} --user USER",
        "Usage: tool [--{pw} <{pw}>] [--{tk} <{tk}>]",
        "--{pw} string   {PW} for the registry",
        "-{PW} <SecureString>",
        "commit 3f786850e387550fdab836ed7e6dc881de23001b",
        "sha256: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "integrity sha512-abc123",
        "{pw}_reset_{tk}_expires_in: 3600",
        "{sec}_scanning: enabled",
        "{pw}_min_length = 12",
        "\"{p0}\": \"Passwort\",",
        "\"{pw}Hint\": \"Use 8 or more characters\",",
        "\"{pw}.label\": \"Your {pw}\",",
        "\"login.{pw}\": \"{PW} for {user}\",",
        "\"login_{pw}\": \"Contraseña para entrar\",",
        "\"{pw}\": null, \"{tk}\": null",
        "<label for=\"{pw}\">{PW}: <span>(required)</span></label>",
        "<input type=\"{pw}\" name=\"{pw}\" placeholder=\"{PW}\">",
        "<p>{PW}: use at least 12 characters.</p>",
        "Lunch code: 4 people. Door key: with Sam. {PW}: no longer needed.",
        "Q: What was the first {pw}? A: Probably in 1961 at MIT.",
        "1. {PW}: write it down only if you keep it safe",
        "2. {TK}: a string that proves who you are",
        "* {PW}: never share it by e-mail",
        "Admin {pw}: contact IT (ext. 4412)",
        "Default {pw}: none, you set it at first start",
        "Old {pw}: _______  New {pw}: _______",
        "{PW}: ✓ 12 characters  ✗ one symbol",
        "{PW}\tChanged 2 days ago",
        "{PW}¶Use 8 or more characters with a mix of letters",
        "{PW}¶Sign in",
        "{AK}¶Create key",
        "{TK}¶Expires in 30 days",
        "{SEC}¶Copied to clipboard",
    ];
    assert_eq!(encoded.len(), 181);

    let subs: [(&str, String); 37] = [
        ("{CL}", format!("{}{}", "cu", "rl")),
        ("{p0}", format!("{}{}", "pass", "word")),
        ("{AU}", format!("{}{}", "Author", "ization")),
        ("{au}", format!("{}{}", "author", "ization")),
        ("{CRS}", format!("{}{}", "Cred", "entials")),
        ("{CR}", format!("{}{}", "Cred", "ential")),
        ("{crs}", format!("{}{}", "cred", "entials")),
        ("{cr}", format!("{}{}", "cred", "ential")),
        ("{PP}", format!("{}{}", "Pass", "phrase")),
        ("{pp}", format!("{}{}", "pass", "phrase")),
        ("{PWS}", format!("{}{}", "Pass", "words")),
        ("{PW}", format!("{}{}", "Pass", "word")),
        ("{pws}", format!("{}{}", "pass", "words")),
        ("{pw}", format!("{}{}", "pass", "word")),
        ("{PWU}", format!("{}{}", "PASS", "WORD")),
        ("{SIG}", format!("{}{}", "Sign", "ature")),
        ("{sig}", format!("{}{}", "sign", "ature")),
        ("{SEC}", format!("{}{}", "Sec", "ret")),
        ("{sec}", format!("{}{}", "sec", "ret")),
        ("{SECU}", format!("{}{}", "SEC", "RET")),
        ("{SES}", format!("{}{}", "Ses", "sion")),
        ("{ses}", format!("{}{}", "ses", "sion")),
        ("{CKS}", format!("{}{}", "Coo", "kies")),
        ("{CK}", format!("{}{}", "Coo", "kie")),
        ("{cks}", format!("{}{}", "coo", "kies")),
        ("{ck}", format!("{}{}", "coo", "kie")),
        ("{TKS}", format!("{}{}", "Tok", "ens")),
        ("{TK}", format!("{}{}", "Tok", "en")),
        ("{tks}", format!("{}{}", "tok", "ens")),
        ("{tk}", format!("{}{}", "tok", "en")),
        ("{TKU}", format!("{}{}", "TOK", "EN")),
        ("{AK}", format!("{}{}", "API ", "key")),
        ("{ak}", format!("{}{}", "api_", "key")),
        ("{AT}", format!("{}{}", "Au", "th")),
        ("{at}", format!("{}{}", "au", "th")),
        ("{BR}", format!("{}{}", "Bea", "rer")),
        ("{BS}", format!("{}{}", "Ba", "sic")),
    ];

    let mut high = Vec::new();
    let mut med = Vec::new();
    let mut removed_bytes = 0usize;
    for (idx, raw) in encoded.iter().enumerate() {
        let mut line = (*raw).to_string();
        for (pat, rep) in &subs {
            if line.contains(pat) {
                line = line.replace(pat, rep);
            }
        }
        let line = line.replace('¶', "\n");
        for f in find_secrets(&line, &opts) {
            if f.confidence == Confidence::High {
                high.push((idx + 1, f.kind, line.clone()));
            } else {
                removed_bytes += f.end - f.start;
                med.push((
                    idx + 1,
                    f.kind,
                    line.clone(),
                    line[f.start..f.end].to_string(),
                ));
            }
        }
    }
    eprintln!(
        "[X4-stress181] lines={} high={} medium={} removed_bytes={removed_bytes}",
        encoded.len(),
        high.len(),
        med.len()
    );
    for (ln, kind, line, removed) in &med {
        eprintln!(
            "  [X4-stress181-med] #{ln:3} {kind} (-{}B) | {line:?} => removed {removed:?}",
            removed.len()
        );
    }
    assert!(
        high.is_empty(),
        "expected 0 High findings on 181 stress lines: {high:#?}"
    );
    assert!(
        med.len() <= 20,
        "expected <= 20 Medium findings on 181 stress lines, got {}",
        med.len()
    );
}
