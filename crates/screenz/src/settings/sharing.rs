use super::*;

pub fn draw(
    p: &mut Page,
    c: &Config,
    cred_hint: Option<&str>,
    draft_ak: &str,
    has_draft_sk: bool,
    policy: &crate::policy::Policy,
) {
    let locked = policy.disable_sharing;
    p.y = 72;
    p.subtitle = if locked {
        crate::policy::SHARING_DISABLED_MESSAGE
    } else {
        "Optional. Captures stay on your computer unless you share them."
    };
    let controls_start = p.items.len();

    p.row(
        "Share to own S3 / R2 bucket",
        "Off by default. First share asks before uploading.",
        46,
        Some((ShareEnable, !locked && c.share.enabled)),
    );
    p.button(ShareTest, "Test connection", 122);

    p.row(
        "Endpoint & region",
        "HTTPS endpoint URL and region",
        46,
        None,
    );
    let ep_label = if c.share.endpoint.is_empty() {
        "https://…r2.cloudflarestorage.com"
    } else {
        &c.share.endpoint
    };
    let region_label = if c.share.region.is_empty() {
        "auto"
    } else {
        &c.share.region
    };
    p.field(ShareEndpoint, ep_label, 372, 0, 294);
    p.field(ShareRegion, region_label, 672, 0, 92);

    p.row(
        "Bucket & prefix",
        "Bucket name and optional prefix",
        46,
        None,
    );
    p.choices(&[(SharePathStyle, "Path-style", 92, c.share.path_style)]);
    let bucket_label = if c.share.bucket.is_empty() {
        "Bucket"
    } else {
        &c.share.bucket
    };
    let prefix_label = if c.share.prefix.is_empty() {
        "Prefix (opt.)"
    } else {
        &c.share.prefix
    };
    p.field(ShareBucket, bucket_label, 372, 0, 176);
    p.field(SharePrefix, prefix_label, 554, 0, 112);

    p.row(
        "Public base URL",
        "Optional custom domain for links",
        46,
        None,
    );
    let pub_label = if c.share.public_url.is_empty() {
        "Optional HTTPS base URL"
    } else {
        &c.share.public_url
    };
    p.field(SharePublicUrl, pub_label, 372, 0, 392);

    let key_detail = match cred_hint {
        Some(hint) => format!("Encrypted via DPAPI ({hint})"),
        None => "Stored encrypted via Windows DPAPI".to_owned(),
    };
    p.row("Access keys", &key_detail, 46, None);
    let save_label = if !draft_ak.is_empty() || has_draft_sk || cred_hint.is_none() {
        "Save keys"
    } else {
        "Clear keys"
    };
    p.button(ShareSaveKeys, save_label, 84);
    let ak_label = if !draft_ak.is_empty() {
        draft_ak
    } else {
        cred_hint.unwrap_or("Access Key ID")
    };
    let sk_label = if has_draft_sk || cred_hint.is_some() {
        "••••••••"
    } else {
        "Secret Key"
    };
    p.field(ShareAccessKey, ak_label, 372, 0, 148);
    p.field(ShareSecretKey, sk_label, 526, 0, 148);

    p.row(
        "Static viewer page",
        "Upload {id}.html with zoom and Download",
        46,
        Some((ShareViewerHtml, c.share.viewer_html)),
    );
    p.choices(&[(ShareFooter, "Screenz footer", 122, c.share.footer)]);

    p.row(
        "Capture and share",
        "Share right after capture, or set a hotkey",
        46,
        Some((ShareCaptureAuto, !locked && c.share.capture_and_share)),
    );
    let hk_label = if c.share.capture_share_key.is_empty() {
        "Not set"
    } else {
        &c.share.capture_share_key
    };
    p.button(ShareRecordKey, hk_label, 122);
    if locked {
        p.lock_from(controls_start);
    }
}
