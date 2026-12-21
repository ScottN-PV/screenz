use super::crypto::{hex_lower, hmac_sha256, sha256};
use crate::Result;
use std::collections::BTreeMap;
use windows::Win32::System::SystemInformation::GetSystemTime;

pub struct SignInput<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub headers: &'a [(String, String)],
    pub payload_sha256: &'a str,
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub region: &'a str,
    pub service: &'a str,
    pub amz_date: &'a str,
    pub date_stamp: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedOutput {
    pub authorization: String,
    pub canonical_request: String,
    pub string_to_sign: String,
    pub signed_headers: String,
    pub signature: String,
}

pub fn utc_now_amz() -> (String, String) {
    let st = unsafe { GetSystemTime() };
    let date_stamp = format!("{:04}{:02}{:02}", st.wYear, st.wMonth, st.wDay);
    let amz_date = format!(
        "{date_stamp}T{:02}{:02}{:02}Z",
        st.wHour, st.wMinute, st.wSecond
    );
    (amz_date, date_stamp)
}

pub fn uri_encode(input: &str, encode_slash: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && b == b'/');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub fn canonical_uri(path: &str) -> String {
    if path.is_empty() || path == "/" {
        return "/".to_owned();
    }
    let has_trailing = path.ends_with('/');
    let mut out = String::new();
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        out.push_str(&uri_encode(seg, true));
    }
    if out.is_empty() || has_trailing {
        out.push('/');
    }
    out
}

pub fn canonical_query(query: &str) -> String {
    if query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => (uri_encode(k, true), uri_encode(v, true)),
            None => (uri_encode(part, true), String::new()),
        })
        .collect();
    pairs.sort();
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    out
}

fn trim_header_value(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut in_quotes = false;
    let mut prev_space = false;
    for ch in trimmed.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            prev_space = false;
            out.push(ch);
        } else if !in_quotes && matches!(ch, ' ' | '\t') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            out.push(ch);
        }
    }
    out
}

pub fn canonical_headers(headers: &[(String, String)]) -> (String, String) {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, value) in headers {
        let key = name.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        grouped
            .entry(key)
            .or_default()
            .push(trim_header_value(value));
    }
    let mut canonical = String::new();
    let mut signed = String::new();
    for (i, (name, vals)) in grouped.iter().enumerate() {
        if i > 0 {
            signed.push(';');
        }
        signed.push_str(name);
        canonical.push_str(name);
        canonical.push(':');
        canonical.push_str(&vals.join(","));
        canonical.push('\n');
    }
    (canonical, signed)
}

pub fn derive_signing_key(
    secret_key: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> Result<[u8; 32]> {
    let mut prefixed = Vec::with_capacity(4 + secret_key.len());
    prefixed.extend_from_slice(b"AWS4");
    prefixed.extend_from_slice(secret_key.as_bytes());
    let k_date = hmac_sha256(&prefixed, date_stamp.as_bytes());
    super::crypto::zeroize_bytes(&mut prefixed);
    let k_date = k_date?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service.as_bytes())?;
    hmac_sha256(&k_service, b"aws4_request")
}

pub fn sign(input: &SignInput<'_>) -> Result<SignedOutput> {
    let uri = canonical_uri(input.path);
    let query = canonical_query(input.query);
    let (canon_headers, signed_headers) = canonical_headers(input.headers);
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        input.method, uri, query, canon_headers, signed_headers, input.payload_sha256
    );
    let scope = format!(
        "{}/{}/{}/aws4_request",
        input.date_stamp, input.region, input.service
    );
    let canon_hash = hex_lower(&sha256(canonical_request.as_bytes())?);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        input.amz_date, scope, canon_hash
    );
    let signing_key = derive_signing_key(
        input.secret_key,
        input.date_stamp,
        input.region,
        input.service,
    )?;
    let signature = hex_lower(&hmac_sha256(&signing_key, string_to_sign.as_bytes())?);
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        input.access_key, scope, signed_headers, signature
    );
    Ok(SignedOutput {
        authorization,
        canonical_request,
        string_to_sign,
        signed_headers,
        signature,
    })
}
