//! Pure-Rust on-device secret detection and masking over UTF-8 text.
//!
//! All scanners operate directly on byte slices in linear time without external
//! dependencies or `unsafe` code. Findings store byte ranges only; secret values
//! are never copied into findings, formatted in `Debug`/`Display`, or logged.
//!
//! # Verified Detector Formats
//!
//! | Kind | Confidence | Rule | Verification Source |
//! | :--- | :--- | :--- | :--- |
//! | `aws_access_key_id` | High / Medium | `(AKIA\|ASIA\|ABIA\|ACCA\|A3T[A-Z0-9])[A-Z2-7]{16}` (20 chars, word boundaries; High when body has a digit `2-7`, Medium when letters only) | AWS IAM Unique Identifiers docs; Gitleaks `aws-access-token` |
//! | `aws_bedrock_api_key` | High | `ABSK[A-Za-z0-9+/]{100,}={0,2}` | AWS Bedrock Long-Term API Keys docs; Gitleaks `aws-amazon-bedrock-api-key-long-lived` |
//! | `azure_ad_client_secret` | High | `[A-Za-z0-9_~.]{3}[0-9]Q~[A-Za-z0-9_~.-]{31,}` | Microsoft Entra ID client secret format; Gitleaks `azure-ad-client-secret` |
//! | `github_token` | High | `gh[pousr]_[A-Za-z0-9]{36+}`, `github_pat_[A-Za-z0-9]{22}_[A-Za-z0-9]{59+}`, or stateless `ghs_[0-9]+_<JWT>` | GitHub Token Formats docs & 2026-04-24 / 2026-10-02 changelogs; Gitleaks |
//! | `gitlab_token` | High | `(glpat\|gldt\|glrt\|glrtr\|glcbt\|glptt\|gloas\|glft\|glimt\|glagent\|glsoat\|glffct)-[A-Za-z0-9_-]{20+}` with up to 2 routable `.`-segments | GitLab Token Overview & Routable Token docs; Gitleaks `gitlab-pat` |
//! | `slack_token` | High | `xoxe.xox[bpars]-...`, `xox[baprsce]-...`, `xoxd-[A-Za-z0-9%+/=_-]{20+}`, `xapp-[0-9]-[A-Za-z0-9]+-[0-9]+-[A-Za-z0-9_-]{16+}` | Slack Token Types docs; Gitleaks `slack-*` |
//! | `slack_webhook` | High | `https://hooks.slack.com/(services\|workflows\|triggers)/T[A-Za-z0-9]{8,12}/...` (accepts `B` or `A` in part 2 for `/services/`) | Slack Incoming Webhooks docs; Gitleaks `slack-webhook-url` |
//! | `stripe_key` | High / Medium | `(sk\|rk)_live_[A-Za-z0-9]{24+}` and `whsec_[A-Za-z0-9+/_-]{24+}={0,2}` (High); `(sk\|rk)_test_[A-Za-z0-9]{24+}` (Medium) | Stripe API Keys & Standard Webhooks docs; Gitleaks `stripe-access-token` |
//! | `google_api_key` | High | `AIza[A-Za-z0-9_-]{35+}` (Google AI Studio `AQ.` omitted: no first-party Google spec for prefix/length) | Google Cloud API Keys docs; Gitleaks `gcp-api-key` |
//! | `google_oauth_token` | High | `GOCSPX-[A-Za-z0-9_-]{28+}` or `ya29\.[A-Za-z0-9_-]{20+}` | Google OAuth 2.0 client secret & access token; Gitleaks |
//! | `openai_api_key` | High | `sk-(proj\|svcacct\|admin)-[A-Za-z0-9_-]{20+}` or `sk-[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20+}` | OpenAI API Key format; Gitleaks `openai-api-key` |
//! | `anthropic_api_key` | High | `sk-ant-[A-Za-z0-9_-]{20+}` | Anthropic API Key format (`sk-ant-api03-`, `sk-ant-admin01-`); Gitleaks `anthropic-api-key` |
//! | `huggingface_token` | High | `hf_[A-Za-z0-9]{34+}` | Hugging Face Access Tokens; Gitleaks `huggingface-access-token` |
//! | `npm_token` | High | `npm_[A-Za-z0-9]{36+}` | GitHub/npm Access Token format blog; Gitleaks `npm-access-token` |
//! | `pypi_token` | High | `pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50+}` or `pypi-AgENdGVzdC5weXBpLm9yZw[A-Za-z0-9_-]{50+}` | PyPI API Token (Macaroon) docs; Gitleaks `pypi-upload-token` |
//! | `sendgrid_api_key` | High | `SG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43+}` | Twilio SendGrid API Key docs; Gitleaks `sendgrid-api-token` |
//! | `twilio_api_key` | Medium | `SK[0-9a-fA-F]{32}` (34 chars, mixed hex) only when `twilio` appears on the same line (identifier, not secret) | Twilio REST API Key SID docs (`^SK[0-9a-fA-F]{32}$`); Gitleaks `twilio-api-key` |
//! | `twilio_auth_token` | Medium | 32 hex chars `[0-9a-fA-F]{32}` assigned to a name containing `twilio` and `token` or `secret` | Twilio Auth Token / API Secret docs |
//! | `jwt` | High | 3-part JWS (`eyJ` header with `"alg"`) or 5-part JWE (`eyJ` header with `"alg"` and `"enc"`) | RFC 7519 (JWS), RFC 7516 (JWE) |
//! | `private_key` | High | PEM / PGP `-----BEGIN <label> PRIVATE KEY-----` (incl. escaped `\n`, prefixed/string-join lines, blank gaps, unlimited body pass, truncated body) or PuTTY `.ppk` `Private-Lines: N` + `N` lines | RFC 7468 (PEM), RFC 4880 (OpenPGP), PuTTY `.ppk` v2/v3 |
//! | `azure_storage_key` | High | `AccountKey` (connection string or JSON/YAML), `SharedAccessKey=`, or SAS `sig=` with `sv=`/`se=`/`sp=` in the same query | Microsoft Azure Storage Shared Key, Service Bus, SAS, & Purview SIT docs |
//! | `url_password` | High | Password span in `scheme://user:PASSWORD@host` (non-empty, non-placeholder) | RFC 3986 URI userinfo |
//! | `auth_header` | High / Medium | `(Proxy-)?Authorization` header (skipping one scheme word; `AWS4-HMAC-SHA256` covers `Signature=`; supports escaped JSON quotes) (High); standalone `Bearer <20+ token, 2+ char classes>` (Medium) | RFC 6750, RFC 7617, RFC 9110, AWS SigV4 |
//! | `aws_secret_access_key` | Medium | 40-char base64 value (`[A-Za-z0-9/+=]{40}`, 2+ char classes) assigned to a name containing `aws` and `secret` | AWS IAM Secret Access Key format |
//! | `generic_secret` | Medium | Context-assigned non-placeholder value (`=`, `:`, `:=`, `=>`, `--flag`, `export`, `set`, `$env:`, `X-Amz-Signature=`, agent-text) | Context assignment heuristic |
//! | `email_address` | High (personal, opt-in) | `<local>` + `@` + `<domain>.<tld>` (excluding URL userinfo, 2..=24-letter TLD) | RFC 5321 / 5322 practical subset |
//! | `payment_card` | High (personal, opt-in) | 13-19 digits (optional single spaces or hyphens in groups), Luhn valid, Visa/Mastercard/Amex/Discover/JCB/Diners IIN prefix & length | ISO/IEC 7812, Luhn mod-10 |

mod context;
mod high;
mod medium;
mod medium_forms;
mod personal;
pub(crate) mod util;

use std::fmt;
use std::str::FromStr;

/// Stable classification of a detected secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum SecretKind {
    AwsAccessKeyId,
    AwsSecretAccessKey,
    AwsBedrockApiKey,
    AzureAdClientSecret,
    GithubToken,
    GitlabToken,
    SlackToken,
    SlackWebhook,
    StripeKey,
    GoogleApiKey,
    GoogleOAuthToken,
    OpenAiApiKey,
    AnthropicApiKey,
    HuggingFaceToken,
    NpmToken,
    PypiToken,
    SendGridApiKey,
    TwilioApiKey,
    TwilioAuthToken,
    Jwt,
    PrivateKey,
    AzureStorageKey,
    UrlPassword,
    AuthHeader,
    GenericSecret,
    EmailAddress,
    PaymentCard,
}

impl SecretKind {
    /// Complete ordered list of all [`SecretKind`] variants.
    pub const ALL: &'static [Self] = &[
        Self::AwsAccessKeyId,
        Self::AwsSecretAccessKey,
        Self::AwsBedrockApiKey,
        Self::AzureAdClientSecret,
        Self::GithubToken,
        Self::GitlabToken,
        Self::SlackToken,
        Self::SlackWebhook,
        Self::StripeKey,
        Self::GoogleApiKey,
        Self::GoogleOAuthToken,
        Self::OpenAiApiKey,
        Self::AnthropicApiKey,
        Self::HuggingFaceToken,
        Self::NpmToken,
        Self::PypiToken,
        Self::SendGridApiKey,
        Self::TwilioApiKey,
        Self::TwilioAuthToken,
        Self::Jwt,
        Self::PrivateKey,
        Self::AzureStorageKey,
        Self::UrlPassword,
        Self::AuthHeader,
        Self::GenericSecret,
        Self::EmailAddress,
        Self::PaymentCard,
    ];

    /// Returns `true` for public credential identifiers that are not secrets on their own
    /// (currently AWS access key IDs and Twilio API key SIDs).
    ///
    /// Callers deciding whether to block an upload or warn a user can distinguish identifiers
    /// from live secret values using this method.
    pub const fn is_identifier(self) -> bool {
        matches!(self, Self::AwsAccessKeyId | Self::TwilioApiKey)
    }

    /// Returns the stable `snake_case` identifier for this secret kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AwsAccessKeyId => "aws_access_key_id",
            Self::AwsSecretAccessKey => "aws_secret_access_key",
            Self::AwsBedrockApiKey => "aws_bedrock_api_key",
            Self::AzureAdClientSecret => "azure_ad_client_secret",
            Self::GithubToken => "github_token",
            Self::GitlabToken => "gitlab_token",
            Self::SlackToken => "slack_token",
            Self::SlackWebhook => "slack_webhook",
            Self::StripeKey => "stripe_key",
            Self::GoogleApiKey => "google_api_key",
            Self::GoogleOAuthToken => "google_oauth_token",
            Self::OpenAiApiKey => "openai_api_key",
            Self::AnthropicApiKey => "anthropic_api_key",
            Self::HuggingFaceToken => "huggingface_token",
            Self::NpmToken => "npm_token",
            Self::PypiToken => "pypi_token",
            Self::SendGridApiKey => "sendgrid_api_key",
            Self::TwilioApiKey => "twilio_api_key",
            Self::TwilioAuthToken => "twilio_auth_token",
            Self::Jwt => "jwt",
            Self::PrivateKey => "private_key",
            Self::AzureStorageKey => "azure_storage_key",
            Self::UrlPassword => "url_password",
            Self::AuthHeader => "auth_header",
            Self::GenericSecret => "generic_secret",
            Self::EmailAddress => "email_address",
            Self::PaymentCard => "payment_card",
        }
    }

    /// Parses a stable `snake_case` secret kind name.
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "aws_access_key_id" => Some(Self::AwsAccessKeyId),
            "aws_secret_access_key" => Some(Self::AwsSecretAccessKey),
            "aws_bedrock_api_key" => Some(Self::AwsBedrockApiKey),
            "azure_ad_client_secret" => Some(Self::AzureAdClientSecret),
            "github_token" => Some(Self::GithubToken),
            "gitlab_token" => Some(Self::GitlabToken),
            "slack_token" => Some(Self::SlackToken),
            "slack_webhook" => Some(Self::SlackWebhook),
            "stripe_key" => Some(Self::StripeKey),
            "google_api_key" => Some(Self::GoogleApiKey),
            "google_oauth_token" => Some(Self::GoogleOAuthToken),
            "openai_api_key" => Some(Self::OpenAiApiKey),
            "anthropic_api_key" => Some(Self::AnthropicApiKey),
            "huggingface_token" => Some(Self::HuggingFaceToken),
            "npm_token" => Some(Self::NpmToken),
            "pypi_token" => Some(Self::PypiToken),
            "sendgrid_api_key" => Some(Self::SendGridApiKey),
            "twilio_api_key" => Some(Self::TwilioApiKey),
            "twilio_auth_token" => Some(Self::TwilioAuthToken),
            "jwt" => Some(Self::Jwt),
            "private_key" => Some(Self::PrivateKey),
            "azure_storage_key" => Some(Self::AzureStorageKey),
            "url_password" => Some(Self::UrlPassword),
            "auth_header" => Some(Self::AuthHeader),
            "generic_secret" => Some(Self::GenericSecret),
            "email_address" => Some(Self::EmailAddress),
            "payment_card" => Some(Self::PaymentCard),
            _ => None,
        }
    }

    /// Specificity tier used to break overlaps at the same confidence level.
    const fn specificity(self) -> u8 {
        match self {
            Self::AwsAccessKeyId
            | Self::AwsBedrockApiKey
            | Self::AzureAdClientSecret
            | Self::GithubToken
            | Self::GitlabToken
            | Self::SlackToken
            | Self::SlackWebhook
            | Self::StripeKey
            | Self::GoogleApiKey
            | Self::GoogleOAuthToken
            | Self::OpenAiApiKey
            | Self::AnthropicApiKey
            | Self::HuggingFaceToken
            | Self::NpmToken
            | Self::PypiToken
            | Self::SendGridApiKey
            | Self::TwilioApiKey
            | Self::Jwt
            | Self::PrivateKey
            | Self::AzureStorageKey => 4,
            Self::UrlPassword
            | Self::AuthHeader
            | Self::AwsSecretAccessKey
            | Self::TwilioAuthToken => 3,
            Self::PaymentCard | Self::EmailAddress => 2,
            Self::GenericSecret => 1,
        }
    }
}

impl fmt::Display for SecretKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unknown [`SecretKind`] name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseSecretKindError;

impl fmt::Display for ParseSecretKindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown secret kind")
    }
}

impl std::error::Error for ParseSecretKindError {}

impl FromStr for SecretKind {
    type Err = ParseSecretKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_name(s).ok_or(ParseSecretKindError)
    }
}

/// Detection confidence level (`Medium < High`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Confidence {
    High,
    Medium,
}

impl Confidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
        }
    }

    const fn rank(self) -> u8 {
        match self {
            Self::High => 2,
            Self::Medium => 1,
        }
    }
}

impl PartialOrd for Confidence {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Confidence {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl fmt::Display for Confidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Byte span of a detected secret value inside the scanned text.
///
/// Always satisfies `start < end <= text.len()` with both offsets on UTF-8 character
/// boundaries. Never stores or formats the secret value itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Finding {
    pub kind: SecretKind,
    pub start: usize,
    pub end: usize,
    pub confidence: Confidence,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}) [{}..{}]",
            self.kind, self.confidence, self.start, self.end
        )
    }
}

/// Controls which optional detector families run in [`find_secrets`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Options {
    /// Include personal identifiers (email addresses and payment card numbers).
    /// Defaults to `false`.
    pub personal: bool,
    /// Include medium-confidence detectors (context assignments, Stripe test keys,
    /// AWS secret access keys). Defaults to `true`.
    pub medium: bool,
}

impl Options {
    /// Creates default scan options (`personal: false`, `medium: true`).
    pub const fn new() -> Self {
        Self {
            personal: false,
            medium: true,
        }
    }

    /// Enables or disables personal identifier detectors (emails and payment cards).
    pub const fn with_personal(mut self, personal: bool) -> Self {
        self.personal = personal;
        self
    }

    /// Enables or disables medium-confidence detectors.
    pub const fn with_medium(mut self, medium: bool) -> Self {
        self.medium = medium;
        self
    }
}

impl Default for Options {
    fn default() -> Self {
        Self::new()
    }
}

/// Byte span of a word in the same text passed to [`find_secrets`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WordSpan {
    pub start: usize,
    pub end: usize,
}

/// Result of mapping a slice of findings to touched word ranges via [`words_for_findings`].
///
/// Any finding index listed in `uncovered_findings` touches **no** word in `words`, which
/// means it is **NOT covered** by word-box redaction (callers must NOT treat an empty match
/// as "nothing to redact").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordsForFindings {
    /// Sorted, merged, non-overlapping index ranges into `words`.
    pub word_ranges: Vec<core::ops::Range<usize>>,
    /// Indices into `findings` that touch no word in `words` (NOT covered).
    pub uncovered_findings: Vec<usize>,
}

/// Result of scanning and masking a text in one step via [`find_and_mask`].
///
/// `findings` contains the first-pass findings indexed into the original input text.
/// `count` is the total number of masked spans across all fixed-point passes (up to 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Masked {
    pub text: String,
    pub findings: Vec<Finding>,
    pub count: usize,
}

/// Scans `text` for secrets according to `options`.
///
/// Returned findings are sorted by `start`, non-overlapping, and on UTF-8 character
/// boundaries. Overlapping candidates are merged into their union span `min(start)..max(end)`
/// with the winning kind and confidence (highest confidence, then specificity, then length).
pub fn find_secrets(text: &str, options: &Options) -> Vec<Finding> {
    find_secrets_with(text, options, true)
}

/// As [`find_secrets`]; `labels_shown = false` is for text joined without its labels, where a line
/// equal to the line before it can be the second copy of a masked value.
pub(crate) fn find_secrets_with(text: &str, options: &Options, labels_shown: bool) -> Vec<Finding> {
    if text.is_empty() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    high::scan_high(text, options, &mut candidates);
    if options.medium {
        medium::scan_medium(text, labels_shown, &mut candidates);
    }
    if options.personal {
        personal::scan_personal(text, &mut candidates);
    }
    resolve_overlaps(text, candidates, false)
}

/// Finds and masks all secrets in `text` in a single call, guaranteeing that findings
/// and masked text always correspond to the same input.
///
/// When the first pass finds at least one secret, re-scans only the modified window
/// (expanded outward by at least 1,024 bytes and two line boundaries on each side) up to
/// 4 total passes until a fixed point is reached, so masking is idempotent without
/// re-scanning unchanged prefix/suffix regions of large inputs.
pub fn find_and_mask(text: &str, options: &Options) -> Masked {
    let findings = find_secrets(text, options);
    if findings.is_empty() {
        return Masked {
            text: text.to_owned(),
            findings,
            count: 0,
        };
    }

    let mut total_count = findings.len();
    let (mut masked, mut mod_start, mut mod_end) = apply_masks_tracked(text, &findings);

    for _ in 0..3 {
        let (win_start, win_end) = expand_rescan_window(&masked, mod_start, mod_end);
        let slice = &masked[win_start..win_end];
        let mut next_findings = find_secrets(slice, options);
        let mid_line_start = win_start > 0 && masked.as_bytes()[win_start - 1] != b'\n';
        for f in &mut next_findings {
            f.start += win_start;
            f.end += win_start;
        }
        if mid_line_start {
            // When the backward window hit its byte cap on a very long single line, ignore
            // any artificial offset-0 finding far before the modified region.
            let near_mod = mod_start.saturating_sub(512);
            next_findings.retain(|f| f.end > near_mod);
        }
        if next_findings.is_empty() {
            break;
        }
        total_count += next_findings.len();
        let (next_masked, next_mod_start, next_mod_end) =
            apply_masks_tracked(&masked, &next_findings);
        masked = next_masked;
        mod_start = next_mod_start;
        mod_end = next_mod_end;
    }

    Masked {
        text: masked,
        findings,
        count: total_count,
    }
}

/// Applies non-overlapping valid findings and returns `(masked, first_mod_start, last_mod_end)`
/// in the output coordinates.
fn apply_masks_tracked(text: &str, findings: &[Finding]) -> (String, usize, usize) {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut first_mod = usize::MAX;
    let mut last_mod = 0usize;
    for f in findings {
        out.push_str(&text[cursor..f.start]);
        let m_start = out.len();
        out.push_str("[secret:");
        out.push_str(f.kind.as_str());
        out.push(']');
        if first_mod == usize::MAX {
            first_mod = m_start;
        }
        last_mod = out.len();
        cursor = f.end;
    }
    out.push_str(&text[cursor..]);
    if first_mod == usize::MAX {
        first_mod = 0;
    }
    (out, first_mod, last_mod)
}

/// Expands `[mod_start..mod_end]` outward to line boundaries at least 1,024 bytes and
/// 2 newlines away on each side (capped at 4,096 bytes per side so single-line multi-MiB
/// inputs never re-scan unchanged regions).
fn expand_rescan_window(text: &str, mod_start: usize, mod_end: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let len = bytes.len();

    let min_ws = mod_start.saturating_sub(4096);
    let mut ws = mod_start.saturating_sub(1024);
    let mut nl_back = 0usize;
    while ws > min_ws {
        if bytes[ws - 1] == b'\n' {
            nl_back += 1;
            if nl_back >= 2 {
                break;
            }
        }
        ws -= 1;
    }
    while ws > 0 && !text.is_char_boundary(ws) {
        ws -= 1;
    }

    let max_we = mod_end.saturating_add(4096).min(len);
    let mut we = mod_end.saturating_add(1024).min(len);
    let mut nl_fwd = 0usize;
    while we < max_we {
        if bytes[we] == b'\n' {
            we += 1;
            nl_fwd += 1;
            if nl_fwd >= 2 {
                break;
            }
            continue;
        }
        we += 1;
    }
    while we < len && !text.is_char_boundary(we) {
        we += 1;
    }
    (ws, we)
}

/// Replaces each finding's byte range in `text` with `[secret:<kind>]`, keeping all
/// bytes outside finding ranges identical.
///
/// Never fails open on out-of-range, mid-character, unsorted, or overlapping findings:
/// valid non-empty ranges are clamped to `text`, widened outward to UTF-8 character
/// boundaries, and merged across overlaps using cluster-union resolution.
pub fn mask_secrets(text: &str, findings: &[Finding]) -> String {
    if findings.is_empty() || text.is_empty() {
        return text.to_owned();
    }

    // Fast path when caller passes already-sorted, non-overlapping valid findings
    // (the guaranteed output of `find_secrets`).
    let is_clean = findings.windows(2).all(|w| w[0].end <= w[1].start)
        && findings.iter().all(|f| {
            f.start < f.end
                && f.end <= text.len()
                && text.is_char_boundary(f.start)
                && text.is_char_boundary(f.end)
        });

    if is_clean {
        return apply_masks(text, findings);
    }

    let normalized = resolve_overlaps(text, findings.to_vec(), true);
    apply_masks(text, &normalized)
}

fn apply_masks(text: &str, findings: &[Finding]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for f in findings {
        if f.start < cursor || f.start >= f.end || f.end > text.len() {
            continue;
        }
        out.push_str(&text[cursor..f.start]);
        out.push_str("[secret:");
        out.push_str(f.kind.as_str());
        out.push(']');
        cursor = f.end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Returns the contiguous index range of `words` (sorted by byte position in the same
/// text) whose byte spans overlap `finding`.
///
/// Returns `0..0` when no word overlaps `finding`. An empty range means the finding is
/// **NOT covered** by any word box; prefer [`words_for_findings`] when mapping multiple
/// findings on the same page so word ordering is checked only once.
pub fn words_for_finding(words: &[WordSpan], finding: &Finding) -> core::ops::Range<usize> {
    if words.is_empty() || finding.start >= finding.end {
        return 0..0;
    }

    let is_monotonic = words_are_monotonic(words);
    words_for_finding_checked(words, finding, is_monotonic)
}

/// Maps all `findings` against `words` while checking `words` ordering only once
/// (`O(W + K log W)` for monotonic word lists).
///
/// Overlapping or adjacent touched word ranges are merged in sorted order. Any finding
/// that touches no word is recorded by index in [`WordsForFindings::uncovered_findings`],
/// explicitly signalling that the finding is **NOT covered** by any word box.
pub fn words_for_findings(words: &[WordSpan], findings: &[Finding]) -> WordsForFindings {
    if findings.is_empty() {
        return WordsForFindings {
            word_ranges: Vec::new(),
            uncovered_findings: Vec::new(),
        };
    }

    let is_monotonic = !words.is_empty() && words_are_monotonic(words);
    let mut raw_ranges: Vec<core::ops::Range<usize>> = Vec::new();
    let mut uncovered_findings: Vec<usize> = Vec::new();

    for (idx, finding) in findings.iter().enumerate() {
        if words.is_empty() || finding.start >= finding.end {
            uncovered_findings.push(idx);
            continue;
        }
        let range = words_for_finding_checked(words, finding, is_monotonic);
        if range.is_empty() {
            uncovered_findings.push(idx);
        } else {
            raw_ranges.push(range);
        }
    }

    raw_ranges.sort_by_key(|r| (r.start, r.end));
    let mut word_ranges: Vec<core::ops::Range<usize>> = Vec::with_capacity(raw_ranges.len());
    for r in raw_ranges {
        if let Some(last) = word_ranges.last_mut()
            && r.start <= last.end
        {
            if r.end > last.end {
                last.end = r.end;
            }
            continue;
        }
        word_ranges.push(r);
    }

    WordsForFindings {
        word_ranges,
        uncovered_findings,
    }
}

fn words_are_monotonic(words: &[WordSpan]) -> bool {
    words
        .windows(2)
        .all(|w| w[0].start <= w[1].start && w[0].end <= w[1].end)
}

fn words_for_finding_checked(
    words: &[WordSpan],
    finding: &Finding,
    is_monotonic: bool,
) -> core::ops::Range<usize> {
    if is_monotonic {
        let mut first = words.partition_point(|w| w.end <= finding.start);
        while first < words.len() && words[first].start >= words[first].end {
            first += 1;
        }
        if first >= words.len() || words[first].start >= finding.end {
            return 0..0;
        }
        let mut last = words.partition_point(|w| w.start < finding.end);
        while last > first && words[last - 1].start >= words[last - 1].end {
            last -= 1;
        }
        if first < last {
            return first..last;
        }
        return 0..0;
    }

    // Fallback for unsorted or nested word spans: smallest enclosing index range.
    let mut first = None;
    let mut last = 0;
    for (idx, w) in words.iter().enumerate() {
        if w.start < w.end && w.start < finding.end && finding.start < w.end {
            if first.is_none() {
                first = Some(idx);
            }
            last = idx + 1;
        }
    }
    match first {
        Some(start) => start..last,
        None => 0..0,
    }
}

/// Merges overlapping candidates into connected clusters in O(k log k) time.
///
/// Each cluster spans `min(start)..max(end)` and takes the kind and confidence of the
/// highest-priority candidate in the cluster (confidence, then specificity, then length).
/// When `clamp_and_widen` is true, out-of-bounds ranges are clamped to `text` and
/// mid-character offsets are widened outward to UTF-8 character boundaries so masking
/// never fails open.
fn resolve_overlaps(text: &str, candidates: Vec<Finding>, clamp_and_widen: bool) -> Vec<Finding> {
    let len = text.len();
    let mut valid = Vec::with_capacity(candidates.len());

    for mut f in candidates {
        if f.start >= f.end {
            continue;
        }
        if clamp_and_widen {
            f.start = f.start.min(len);
            f.end = f.end.min(len);
            if f.start >= f.end {
                continue;
            }
            while f.start > 0 && !text.is_char_boundary(f.start) {
                f.start -= 1;
            }
            while f.end < len && !text.is_char_boundary(f.end) {
                f.end += 1;
            }
        } else if f.end > len || !text.is_char_boundary(f.start) || !text.is_char_boundary(f.end) {
            continue;
        }
        valid.push(f);
    }

    if valid.len() <= 1 {
        return valid;
    }

    valid.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| b.end.cmp(&a.end)));

    let mut merged = Vec::with_capacity(valid.len());
    let mut cluster_start = valid[0].start;
    let mut cluster_end = valid[0].end;
    let mut winner = valid[0];

    for c in valid.into_iter().skip(1) {
        if c.start < cluster_end {
            if c.end > cluster_end {
                cluster_end = c.end;
            }
            if is_higher_priority(&c, &winner) {
                winner = c;
            }
        } else {
            merged.push(Finding {
                kind: winner.kind,
                start: cluster_start,
                end: cluster_end,
                confidence: winner.confidence,
            });
            cluster_start = c.start;
            cluster_end = c.end;
            winner = c;
        }
    }

    merged.push(Finding {
        kind: winner.kind,
        start: cluster_start,
        end: cluster_end,
        confidence: winner.confidence,
    });
    merged
}

fn is_higher_priority(cand: &Finding, cur: &Finding) -> bool {
    let cand_key = (
        cand.confidence.rank(),
        cand.kind.specificity(),
        cand.end - cand.start,
    );
    let cur_key = (
        cur.confidence.rank(),
        cur.kind.specificity(),
        cur.end - cur.start,
    );
    match cand_key.cmp(&cur_key) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => (cand.start, cand.kind) < (cur.start, cur.kind),
    }
}
