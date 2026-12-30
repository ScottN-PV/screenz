use super::{
    ShareConfig,
    crypto::{SecretString, hex_lower, random_id, sha256},
    html::{ViewerHtml, render_viewer_html},
    sigv4::{SignInput, sign, utc_now_amz},
};
use crate::Result;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{HSTRING, w},
};

pub const MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Debug)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: SecretString,
}

impl Credentials {
    pub fn validate(&self) -> Result<()> {
        let ak = self.access_key_id.trim();
        let sk = self.secret_access_key.as_str().trim();
        if ak.is_empty() || sk.is_empty() {
            return Err("Access key ID and secret access key are required.".into());
        }
        if ak.bytes().any(|b| b <= 0x20 || b == 0x7f) || sk.bytes().any(|b| b <= 0x20 || b == 0x7f)
        {
            return Err("Credentials cannot contain whitespace or control characters.".into());
        }
        Ok(())
    }

    pub fn hint(&self) -> String {
        let ak = self.access_key_id.trim();
        let chars: Vec<char> = ak.chars().collect();
        if chars.len() <= 6 {
            "••••".to_owned()
        } else {
            let prefix: String = chars[..4].iter().collect();
            let suffix: String = chars[chars.len() - 4..].iter().collect();
            format!("{prefix}…{suffix}")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub base_path: String,
}

impl ParsedUrl {
    pub fn parse(raw: &str, label: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("{label} is required.").into());
        }
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(format!("{label} contains invalid characters.").into());
        }
        let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = trimmed.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(format!("{label} must start with https://.").into());
        };
        if rest.contains('?') || rest.contains('#') {
            return Err(format!("{label} must not contain a query or fragment.").into());
        }
        let (authority, path_part) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err(format!("{label} has an invalid host.").into());
        }
        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let close = bracketed
                .find(']')
                .ok_or_else(|| format!("{label} has an invalid IPv6 host."))?;
            let host = &bracketed[..close];
            let tail = &bracketed[close + 1..];
            let port = if tail.is_empty() {
                if https { 443 } else { 80 }
            } else if let Some(p) = tail.strip_prefix(':') {
                p.parse::<u16>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("{label} has an invalid port."))?
            } else {
                return Err(format!("{label} has an invalid host.").into());
            };
            (host.to_ascii_lowercase(), port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            let port = p
                .parse::<u16>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| format!("{label} has an invalid port."))?;
            (h.to_ascii_lowercase(), port)
        } else {
            (authority.to_ascii_lowercase(), if https { 443 } else { 80 })
        };
        if host.is_empty()
            || host
                .bytes()
                .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':')))
        {
            return Err(format!("{label} has an invalid host.").into());
        }
        if !https {
            #[cfg(not(any(test, feature = "setup-test")))]
            {
                return Err(format!("{label} must use HTTPS.").into());
            }
            #[cfg(any(test, feature = "setup-test"))]
            {
                if host != "127.0.0.1" && host != "localhost" && host != "::1" {
                    return Err(format!("{label} must use HTTPS.").into());
                }
            }
        }
        let base_path = path_part.trim_end_matches('/').to_owned();
        Ok(Self {
            https,
            host,
            port,
            base_path,
        })
    }

    pub fn host_header(&self) -> String {
        let default_port = if self.https { 443 } else { 80 };
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == default_port {
            host
        } else {
            format!("{host}:{port}", port = self.port)
        }
    }

    pub fn base_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}{}", self.host_header(), self.base_path)
    }
}

pub fn validate_bucket(bucket: &str) -> Result<String> {
    let b = bucket.trim();
    if !(3..=63).contains(&b.len()) {
        return Err("Bucket name must be 3 to 63 characters.".into());
    }
    if !b
        .bytes()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'.')
    {
        return Err("Bucket name may contain only lowercase letters, digits, '-' and '.'.".into());
    }
    if !b.as_bytes()[0].is_ascii_alphanumeric()
        || !b.as_bytes()[b.len() - 1].is_ascii_alphanumeric()
        || b.contains("..")
    {
        return Err("Bucket name has an invalid format.".into());
    }
    Ok(b.to_owned())
}

pub fn validate_region(region: &str) -> Result<String> {
    let r = region.trim();
    if r.is_empty() {
        return Ok("auto".to_owned());
    }
    if r.len() > 64
        || !r
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err("Region contains invalid characters.".into());
    }
    Ok(r.to_owned())
}

pub fn is_r2_api_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == "r2.cloudflarestorage.com" || h.ends_with(".r2.cloudflarestorage.com")
}

pub fn encode_key_path(key: &str) -> String {
    let trimmed = key.trim_start_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .split('/')
        .map(|seg| super::sigv4::uri_encode(seg, true))
        .collect::<Vec<_>>()
        .join("/")
}

pub fn normalize_prefix(prefix: &str) -> Result<String> {
    let p = prefix.trim();
    if p.is_empty() {
        return Ok(String::new());
    }
    if p.contains('\\')
        || p.bytes()
            .any(|b| b <= 0x1f || b == 0x7f || b == b'?' || b == b'#')
    {
        return Err("Key prefix contains invalid characters.".into());
    }
    let stripped = p.strip_prefix('/').unwrap_or(p);
    let trimmed = stripped.strip_suffix('/').unwrap_or(stripped);
    if trimmed.is_empty() {
        if p.len() > 1 {
            return Err("Key prefix must not contain empty path segments.".into());
        }
        return Ok(String::new());
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err("Key prefix must not contain empty, '.' or '..' segments.".into());
        }
    }
    Ok(format!("{trimmed}/"))
}

pub struct S3Target {
    pub endpoint: ParsedUrl,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub public_base: Option<ParsedUrl>,
}

impl S3Target {
    pub fn from_config(cfg: &ShareConfig) -> Result<Self> {
        let endpoint = ParsedUrl::parse(&cfg.endpoint, "Endpoint URL")?;
        let bucket = validate_bucket(&cfg.bucket)?;
        let region = validate_region(&cfg.region)?;
        let prefix = normalize_prefix(&cfg.prefix)?;
        let public_base = if cfg.public_url.trim().is_empty() {
            None
        } else {
            Some(ParsedUrl::parse(&cfg.public_url, "Public base URL")?)
        };
        Ok(Self {
            endpoint,
            region,
            bucket,
            prefix,
            path_style: cfg.path_style,
            public_base,
        })
    }

    fn request_host_and_path(&self, key: Option<&str>) -> (ParsedUrl, String) {
        if self.path_style {
            let mut path = format!("{}/{}", self.endpoint.base_path, self.bucket);
            if let Some(k) = key {
                path.push('/');
                path.push_str(k.trim_start_matches('/'));
            }
            (self.endpoint.clone(), path)
        } else {
            let host = format!("{}.{}", self.bucket, self.endpoint.host);
            let url = ParsedUrl {
                https: self.endpoint.https,
                host,
                port: self.endpoint.port,
                base_path: self.endpoint.base_path.clone(),
            };
            let path = match key {
                Some(k) => format!("{}/{}", self.endpoint.base_path, k.trim_start_matches('/')),
                None => {
                    if self.endpoint.base_path.is_empty() {
                        "/".to_owned()
                    } else {
                        format!("{}/", self.endpoint.base_path)
                    }
                }
            };
            (url, path)
        }
    }

    pub fn public_url_for(&self, key: &str) -> String {
        let encoded = encode_key_path(key);
        if let Some(public) = &self.public_base {
            format!("{}/{encoded}", public.base_url())
        } else {
            let (host_url, path) = self.request_host_and_path(Some(key.trim_start_matches('/')));
            let encoded_path = super::sigv4::canonical_uri(&path);
            let scheme = if host_url.https { "https" } else { "http" };
            format!("{scheme}://{}{encoded_path}", host_url.host_header())
        }
    }
}

struct Handle(*mut c_void);
impl Handle {
    fn new(h: *mut c_void) -> Result<Self> {
        if h.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self(h))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

pub(crate) struct HttpResponse {
    pub(crate) status: u32,
    pub(crate) body: Vec<u8>,
}

pub(crate) fn send_http(
    target: &ParsedUrl,
    method: &str,
    path_and_query: &str,
    headers: &[(String, String)],
    body: &[u8],
    allow_https_redirect: bool,
) -> Result<HttpResponse> {
    if body.len() > MAX_UPLOAD_BYTES {
        return Err("Capture exceeds 25 MiB share limit. Use Save as instead.".into());
    }
    let flags = if target.https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let redirect_policy = if allow_https_redirect && target.https {
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP
    } else {
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER
    };
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("Screenz"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        ))?;
        let http2 = WINHTTP_PROTOCOL_FLAG_HTTP2;
        let _ = WinHttpSetOption(
            Some(session.0),
            WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
            Some(&http2.to_ne_bytes()),
        );
        WinHttpSetTimeouts(session.0, 5000, 10000, 30000, 30000)?;
        let connect_host = if target.host.contains(':') {
            format!("[{}]", target.host)
        } else {
            target.host.clone()
        };
        let server = Handle::new(WinHttpConnect(
            session.0,
            &HSTRING::from(connect_host),
            target.port,
            0,
        ))?;
        let req = Handle::new(WinHttpOpenRequest(
            server.0,
            &HSTRING::from(method),
            &HSTRING::from(path_and_query),
            None,
            None,
            null(),
            flags,
        ))?;
        for (key, value) in [
            (WINHTTP_OPTION_REDIRECT_POLICY, redirect_policy),
            (
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
            ),
        ] {
            WinHttpSetOption(Some(req.0), key, Some(&value.to_ne_bytes()))?;
        }
        for (name, val) in headers {
            if name.eq_ignore_ascii_case("host") {
                continue;
            }
            let line = format!("{name}: {val}\r\n");
            let wide: Vec<u16> = line.encode_utf16().collect();
            WinHttpAddRequestHeaders(
                req.0,
                &wide,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )?;
        }
        let total_len = u32::try_from(body.len()).map_err(|_| "payload too large")?;
        WinHttpSendRequest(req.0, None, None, 0, total_len, 0)?;
        let mut offset = 0usize;
        while offset < body.len() {
            let chunk = &body[offset..(offset + 65536).min(body.len())];
            let mut written = 0u32;
            WinHttpWriteData(
                req.0,
                Some(chunk.as_ptr().cast()),
                chunk.len() as u32,
                &raw mut written,
            )?;
            if written == 0 {
                return Err("network write stalled".into());
            }
            offset += written as usize;
        }
        WinHttpReceiveResponse(req.0, null_mut())?;
        let mut status = 0u32;
        let mut status_len = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&raw mut status).cast()),
            &mut status_len,
            null_mut(),
        )?;
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        while out.len() < MAX_RESPONSE_BYTES {
            let want = (MAX_RESPONSE_BYTES - out.len()).min(buf.len()) as u32;
            let mut count = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), want, &mut count)?;
            if count == 0 {
                break;
            }
            out.extend_from_slice(&buf[..count as usize]);
        }
        Ok(HttpResponse { status, body: out })
    }
}

fn signed_request(
    target: &S3Target,
    creds: &Credentials,
    method: &str,
    key: Option<&str>,
    query: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<HttpResponse> {
    creds.validate()?;
    let (host_url, path) = target.request_host_and_path(key);
    let payload_hash = hex_lower(&sha256(body)?);
    let (amz_date, date_stamp) = utc_now_amz();
    let mut headers = vec![
        ("host".to_owned(), host_url.host_header()),
        ("x-amz-content-sha256".to_owned(), payload_hash.clone()),
        ("x-amz-date".to_owned(), amz_date.clone()),
    ];
    if let Some(ct) = content_type {
        headers.push(("content-type".to_owned(), ct.to_owned()));
    }
    let signed = sign(&SignInput {
        method,
        path: &path,
        query,
        headers: &headers,
        payload_sha256: &payload_hash,
        access_key: creds.access_key_id.trim(),
        secret_key: creds.secret_access_key.as_str().trim(),
        region: &target.region,
        service: "s3",
        amz_date: &amz_date,
        date_stamp: &date_stamp,
    })?;
    headers.push(("Authorization".to_owned(), signed.authorization));
    let encoded_path = super::sigv4::canonical_uri(&path);
    let path_and_query = if query.is_empty() {
        encoded_path
    } else {
        format!("{encoded_path}?{}", super::sigv4::canonical_query(query))
    };
    send_http(&host_url, method, &path_and_query, &headers, body, false)
}

pub fn put_object(
    target: &S3Target,
    creds: &Credentials,
    key: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    if crate::policy::current().disable_sharing {
        return Err(crate::policy::SHARING_DISABLED_MESSAGE.into());
    }
    if body.len() > MAX_UPLOAD_BYTES {
        return Err("Capture exceeds 25 MiB share limit. Use Save as instead.".into());
    }
    let resp = signed_request(
        target,
        creds,
        "PUT",
        Some(key),
        "",
        Some(content_type),
        body,
    )?;
    if (200..300).contains(&resp.status) {
        Ok(())
    } else {
        Err(format!("Upload failed (HTTP {}).", resp.status).into())
    }
}

pub fn delete_object(target: &S3Target, creds: &Credentials, key: &str) -> Result<()> {
    let resp = signed_request(target, creds, "DELETE", Some(key), "", None, b"")?;
    if (200..300).contains(&resp.status) || resp.status == 404 {
        Ok(())
    } else {
        Err(format!("Delete failed (HTTP {}).", resp.status).into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadResult {
    pub id: String,
    pub url: String,
    pub image_key: String,
    pub html_key: Option<String>,
}

pub fn upload_capture(
    cfg: &ShareConfig,
    creds: &Credentials,
    png_bytes: &[u8],
    width: u32,
    height: u32,
) -> Result<UploadResult> {
    if crate::policy::current().disable_sharing {
        return Err(crate::policy::SHARING_DISABLED_MESSAGE.into());
    }
    if png_bytes.len() > MAX_UPLOAD_BYTES {
        return Err("Capture exceeds 25 MiB share limit. Use Save as instead.".into());
    }
    if png_bytes.len() < PNG_SIGNATURE.len() || &png_bytes[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err("Capture is not a valid PNG image.".into());
    }
    let target = S3Target::from_config(cfg)?;
    let id = random_id()?;
    let image_filename = format!("{id}.png");
    let image_key = format!("{}{image_filename}", target.prefix);
    put_object(&target, creds, &image_key, "image/png", png_bytes)?;

    if cfg.viewer_html {
        let html_key = format!("{}{id}.html", target.prefix);
        let og_image_url = target.public_url_for(&image_key);
        let html = render_viewer_html(&ViewerHtml {
            image_filename: &image_filename,
            og_image_url: &og_image_url,
            width,
            height,
            show_footer: cfg.footer,
        });
        if let Err(err) = put_object(
            &target,
            creds,
            &html_key,
            "text/html; charset=utf-8",
            html.as_bytes(),
        ) {
            let _ = delete_object(&target, creds, &image_key);
            return Err(err);
        }
        let url = target.public_url_for(&html_key);
        Ok(UploadResult {
            id,
            url,
            image_key,
            html_key: Some(html_key),
        })
    } else {
        let url = target.public_url_for(&image_key);
        Ok(UploadResult {
            id,
            url,
            image_key,
            html_key: None,
        })
    }
}

pub fn delete_shared(
    cfg: &ShareConfig,
    creds: &Credentials,
    image_key: &str,
    html_key: Option<&str>,
) -> Result<()> {
    let target = S3Target::from_config(cfg)?;
    let mut first_err: Result<()> = Ok(());
    if let Err(e) = delete_object(&target, creds, image_key) {
        first_err = Err(e);
    }
    if let Some(hk) = html_key
        && !hk.is_empty()
        && let Err(e) = delete_object(&target, creds, hk)
        && first_err.is_ok()
    {
        first_err = Err(e);
    }
    first_err
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestOutcome {
    pub message: String,
    pub warning: Option<String>,
}

fn probe_public_listing(target_url: &ParsedUrl, path: &str) -> bool {
    let list_pq = format!("{}?list-type=2", super::sigv4::canonical_uri(path));
    if let Ok(resp) = send_http(target_url, "GET", &list_pq, &[], b"", false)
        && resp.status == 200
    {
        let body_text = String::from_utf8_lossy(&resp.body);
        if body_text.contains("ListBucketResult") || body_text.is_empty() {
            return true;
        }
    }
    false
}

pub fn test_connection(cfg: &ShareConfig, creds: &Credentials) -> Result<TestOutcome> {
    if crate::policy::current().disable_sharing {
        return Err(crate::policy::SHARING_DISABLED_MESSAGE.into());
    }
    let target = S3Target::from_config(cfg)?;
    creds.validate()?;
    let probe_id = random_id()?;
    let probe_key = format!("{}.screenz-probe-{probe_id}.txt", target.prefix);
    let probe_body = b"screenz-preflight-probe";

    if let Err(err) = put_object(
        &target,
        creds,
        &probe_key,
        "text/plain; charset=utf-8",
        probe_body,
    ) {
        // Attempt best-effort cleanup in case the server accepted the PUT before timing out.
        let _ = delete_object(&target, creds, &probe_key);
        return Err(err);
    }

    let mut warnings: Vec<String> = Vec::new();
    if is_r2_api_host(&target.endpoint.host) && target.public_base.is_none() {
        warnings.push(
            "Warning: Cloudflare R2 API URLs return HTTP 403 publicly and expose your account ID. Set a Public base URL."
                .to_owned(),
        );
    }
    if let Some(public) = &target.public_base {
        let public_path = format!("{}/{}", public.base_path, encode_key_path(&probe_key));
        match send_http(public, "GET", &public_path, &[], b"", true) {
            Ok(resp) if resp.status == 200 && resp.body == probe_body => {}
            Ok(resp) => {
                warnings.push(format!(
                    "Public base URL returned HTTP {} for the probe object.",
                    resp.status
                ));
            }
            Err(e) => {
                warnings.push(format!("Could not verify public base URL: {e}"));
            }
        }
    }

    let delete_res = delete_object(&target, creds, &probe_key);

    // Anonymous bucket listing check on bucket endpoint AND public base URL (if distinct).
    let (list_host, list_path) = target.request_host_and_path(None);
    let mut public_listing = probe_public_listing(&list_host, &list_path);
    if !public_listing && let Some(public) = &target.public_base {
        let pub_list_path = if public.base_path.is_empty() {
            "/"
        } else {
            public.base_path.as_str()
        };
        let same_target = public.https == list_host.https
            && public.host == list_host.host
            && public.port == list_host.port
            && pub_list_path.trim_end_matches('/') == list_path.trim_end_matches('/');
        if !same_target {
            public_listing = probe_public_listing(public, pub_list_path);
        }
    }
    if public_listing {
        warnings.push(
            "Warning: bucket allows public directory listing. Disable public ListBucket access."
                .to_owned(),
        );
    }

    delete_res?;

    let warning = (!warnings.is_empty()).then(|| warnings.join(" "));
    let message = if warning.is_some() {
        "Connected with warning.".to_owned()
    } else if target.public_base.is_some() {
        "Connection and public URL verified.".to_owned()
    } else {
        "Connection verified (upload and delete succeeded).".to_owned()
    };
    Ok(TestOutcome { message, warning })
}
