//! Pure-Rust IT administrator policy evaluation for Screenz.
//!
//! Restrictions fail closed and retention limits fail safe:
//! - `Disable*` values: absent or `REG_DWORD(0)` means unrestricted; any other present value
//!   (non-zero DWORD or any other type/size) means restricted. The most restrictive hive wins
//!   (logical OR across HKLM and HKCU).
//! - Unreadable policy key or value (any error other than not-found): all four `Disable*`
//!   flags fail closed (`true`), retention limits are left unset (`None`) so unreadability
//!   never triggers deletion, and `unreadable` is `true`.
//! - `HistoryMaxItems` (`10..=100_000`) and `HistoryMaxMegabytes` (`64..=1_048_576`): only valid
//!   `REG_DWORD` values in range take effect; invalid values are ignored and recorded in
//!   `invalid` (never lowering a limit). Across hives, the lower valid value wins.

/// Registry subkey under `HKLM` and `HKCU` (64-bit view, read-only).
pub const POLICY_SUBKEY: &str = r"Software\Policies\Screenz";

/// Registry value names under [`POLICY_SUBKEY`].
pub const VAL_DISABLE_SHARING: &str = "DisableSharing";
pub const VAL_DISABLE_AGENT_SERVER: &str = "DisableAgentServer";
pub const VAL_DISABLE_CLI: &str = "DisableCli";
pub const VAL_DISABLE_UPDATE_CHECK: &str = "DisableUpdateCheck";
pub const VAL_HISTORY_MAX_ITEMS: &str = "HistoryMaxItems";
pub const VAL_HISTORY_MAX_MEGABYTES: &str = "HistoryMaxMegabytes";

/// Valid inclusive bounds for `HistoryMaxItems`.
pub const HISTORY_MAX_ITEMS_MIN: u32 = 10;
pub const HISTORY_MAX_ITEMS_MAX: u32 = 100_000;

/// Valid inclusive bounds for `HistoryMaxMegabytes` (in MiB).
pub const HISTORY_MAX_MEGABYTES_MIN: u32 = 64;
pub const HISTORY_MAX_MEGABYTES_MAX: u32 = 1_048_576;

/// Stable error code for CLI `--json` errors when `DisableCli` blocks a command.
pub const POLICY_DISABLED_CODE: &str = "policy_disabled";
/// CLI exit code when `DisableCli` blocks a command.
pub const CLI_EXIT_POLICY_DISABLED: u8 = 4;

/// Fixed user-facing notices and error messages for policy-managed features.
pub const SHARING_DISABLED_MESSAGE: &str = "Sharing is turned off by your organization.";
pub const AGENT_SERVER_DISABLED_MESSAGE: &str =
    "The Screenz agent server is turned off by your organization.";
pub const CLI_DISABLED_MESSAGE: &str = "screenz-cli is turned off by your organization.";
pub const UPDATES_MANAGED_MESSAGE: &str = "Updates are managed by your organization.";
pub const ABOUT_MANAGED_MESSAGE: &str = "Some settings are managed by your organization.";
pub const HISTORY_MANAGED_MESSAGE: &str =
    "History retention limits are managed by your organization.";

/// Source registry hive for a policy read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyHive {
    Hklm,
    Hkcu,
}

impl PolicyHive {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hklm => "HKLM",
            Self::Hkcu => "HKCU",
        }
    }
}

/// Raw outcome of reading one policy value from one registry hive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RawPolicyValue {
    #[default]
    Absent,
    Dword(u32),
    Other,
    ReadError,
}

/// Raw values read from one registry hive's `Software\Policies\Screenz` key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawPolicyKey {
    /// True if the policy key existed or could not be opened due to a non-not-found error.
    pub key_read_error: bool,
    pub disable_sharing: RawPolicyValue,
    pub disable_agent_server: RawPolicyValue,
    pub disable_cli: RawPolicyValue,
    pub disable_update_check: RawPolicyValue,
    pub history_max_items: RawPolicyValue,
    pub history_max_megabytes: RawPolicyValue,
}

impl RawPolicyKey {
    fn has_read_error(&self) -> bool {
        self.key_read_error
            || matches!(self.disable_sharing, RawPolicyValue::ReadError)
            || matches!(self.disable_agent_server, RawPolicyValue::ReadError)
            || matches!(self.disable_cli, RawPolicyValue::ReadError)
            || matches!(self.disable_update_check, RawPolicyValue::ReadError)
            || matches!(self.history_max_items, RawPolicyValue::ReadError)
            || matches!(self.history_max_megabytes, RawPolicyValue::ReadError)
    }
}

/// Reporting state for a boolean `Disable*` policy value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoolPolicyState {
    #[default]
    Off,
    On,
    Unreadable,
}

impl BoolPolicyState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Unreadable => "unreadable",
        }
    }
}

/// Reporting state for a numeric retention policy value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LimitPolicyState {
    #[default]
    Off,
    Valid(u64),
    Invalid,
    Unreadable,
}

impl LimitPolicyState {
    pub const fn state_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Valid(_) => "valid",
            Self::Invalid => "invalid",
            Self::Unreadable => "unreadable",
        }
    }

    pub const fn value(self) -> Option<u64> {
        match self {
            Self::Valid(v) => Some(v),
            _ => None,
        }
    }
}

/// Per-value reporting state and winning hive source (`None` renders as `"none"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PolicyField<T> {
    pub state: T,
    pub source: Option<PolicyHive>,
}

impl<T> PolicyField<T> {
    pub const fn source_str(&self) -> &'static str {
        match self.source {
            Some(hive) => hive.as_str(),
            None => "none",
        }
    }
}

/// Effective History retention limits after applying policy caps to user settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectiveHistoryLimits {
    pub enabled: bool,
    pub items: u64,
    pub bytes: u64,
    /// True when the user turned History retention off, but a valid policy forced it on.
    pub forced_on: bool,
    /// True when the policy lowered `items` below the user's configured value.
    pub items_capped: bool,
    /// True when the policy lowered `bytes` below the user's configured value.
    pub bytes_capped: bool,
}

/// Effective evaluated administrator policy across HKLM and HKCU.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub disable_sharing: bool,
    pub disable_agent_server: bool,
    pub disable_cli: bool,
    pub disable_update_check: bool,
    pub history_max_items: Option<u64>,
    pub history_max_bytes: Option<u64>,
    pub invalid: Vec<&'static str>,
    pub unreadable: bool,
    pub sharing_detail: PolicyField<BoolPolicyState>,
    pub agent_server_detail: PolicyField<BoolPolicyState>,
    pub cli_detail: PolicyField<BoolPolicyState>,
    pub update_check_detail: PolicyField<BoolPolicyState>,
    pub history_max_items_detail: PolicyField<LimitPolicyState>,
    pub history_max_megabytes_detail: PolicyField<LimitPolicyState>,
}

impl Policy {
    /// Returns `true` if any policy restriction, valid retention limit, or unreadable state is active.
    pub fn any(&self) -> bool {
        self.disable_sharing
            || self.disable_agent_server
            || self.disable_cli
            || self.disable_update_check
            || self.history_max_items.is_some()
            || self.history_max_bytes.is_some()
            || self.unreadable
    }

    /// Returns `true` when the MCP agent server is disabled (`DisableAgentServer` or `DisableCli`).
    pub const fn agent_server_disabled(&self) -> bool {
        self.disable_agent_server || self.disable_cli
    }

    /// Returns `true` if at least one valid History retention limit is enforced by policy.
    pub const fn has_history_limits(&self) -> bool {
        self.history_max_items.is_some() || self.history_max_bytes.is_some()
    }

    /// Combines user History retention settings with active policy limits.
    ///
    /// - When `user_enabled` is `false`, stored user dimensions are ignored (treated as `u64::MAX`,
    ///   i.e. no limit) before taking `min`.
    /// - Effective limit is `min(user, policy)` per dimension.
    /// - When any valid policy limit is set, retention is forced on.
    /// - Lower user values are preserved when `user_enabled` is `true`.
    pub const fn effective_history_limits(
        &self,
        user_enabled: bool,
        user_items: u64,
        user_bytes: u64,
    ) -> EffectiveHistoryLimits {
        let has_policy = self.has_history_limits();
        let enabled = user_enabled || has_policy;
        let forced_on = !user_enabled && has_policy;
        let base_items = if user_enabled { user_items } else { u64::MAX };
        let base_bytes = if user_enabled { user_bytes } else { u64::MAX };
        let items = match self.history_max_items {
            Some(p) if p < base_items => p,
            _ => base_items,
        };
        let bytes = match self.history_max_bytes {
            Some(p) if p < base_bytes => p,
            _ => base_bytes,
        };
        let items_capped = match self.history_max_items {
            Some(p) => p < base_items,
            None => false,
        };
        let bytes_capped = match self.history_max_bytes {
            Some(p) => p < base_bytes,
            None => false,
        };
        EffectiveHistoryLimits {
            enabled,
            items,
            bytes,
            forced_on,
            items_capped,
            bytes_capped,
        }
    }

    /// Evaluates raw registry reads from hives (ordered by precedence, e.g. `[HKLM, HKCU]`).
    pub fn from_hives(entries: &[(PolicyHive, RawPolicyKey)]) -> Self {
        let mut policy = Self::default();
        let mut unreadable_hive: Option<PolicyHive> = None;

        for &(hive, raw) in entries {
            if raw.has_read_error() {
                policy.unreadable = true;
                if unreadable_hive.is_none() {
                    unreadable_hive = Some(hive);
                }
            }
        }

        // Helper to push an invalid value name once.
        let mut push_invalid = |name: &'static str| {
            if !policy.invalid.contains(&name) {
                policy.invalid.push(name);
            }
        };

        // Evaluate each boolean Disable* value across hives (OR; HKLM source wins on tie).
        let eval_disable = |getter: fn(&RawPolicyKey) -> RawPolicyValue,
                            val_name: &'static str,
                            push_inv: &mut dyn FnMut(&'static str)|
         -> (bool, PolicyField<BoolPolicyState>) {
            let mut restricted = false;
            let mut source: Option<PolicyHive> = None;
            let mut unreadable_src: Option<PolicyHive> = None;

            for &(hive, raw) in entries {
                if raw.key_read_error {
                    if unreadable_src.is_none() {
                        unreadable_src = Some(hive);
                    }
                    continue;
                }
                match getter(&raw) {
                    RawPolicyValue::Absent | RawPolicyValue::Dword(0) => {}
                    RawPolicyValue::Dword(_) => {
                        restricted = true;
                        if source.is_none() {
                            source = Some(hive);
                        }
                    }
                    RawPolicyValue::Other => {
                        restricted = true;
                        push_inv(val_name);
                        if source.is_none() {
                            source = Some(hive);
                        }
                    }
                    RawPolicyValue::ReadError => {
                        if unreadable_src.is_none() {
                            unreadable_src = Some(hive);
                        }
                    }
                }
            }

            if policy.unreadable {
                let effective_src = if restricted {
                    source
                } else {
                    unreadable_src.or(unreadable_hive)
                };
                let state = if restricted {
                    BoolPolicyState::On
                } else {
                    BoolPolicyState::Unreadable
                };
                (
                    true,
                    PolicyField {
                        state,
                        source: effective_src,
                    },
                )
            } else if restricted {
                (
                    true,
                    PolicyField {
                        state: BoolPolicyState::On,
                        source,
                    },
                )
            } else {
                (
                    false,
                    PolicyField {
                        state: BoolPolicyState::Off,
                        source: None,
                    },
                )
            }
        };

        let (dis_share, share_det) = eval_disable(
            |r| r.disable_sharing,
            VAL_DISABLE_SHARING,
            &mut push_invalid,
        );
        let (dis_agent, agent_det) = eval_disable(
            |r| r.disable_agent_server,
            VAL_DISABLE_AGENT_SERVER,
            &mut push_invalid,
        );
        let (dis_cli, cli_det) =
            eval_disable(|r| r.disable_cli, VAL_DISABLE_CLI, &mut push_invalid);
        let (dis_upd, upd_det) = eval_disable(
            |r| r.disable_update_check,
            VAL_DISABLE_UPDATE_CHECK,
            &mut push_invalid,
        );

        policy.disable_sharing = dis_share;
        policy.sharing_detail = share_det;
        policy.disable_agent_server = dis_agent;
        policy.agent_server_detail = agent_det;
        policy.disable_cli = dis_cli;
        policy.cli_detail = cli_det;
        policy.disable_update_check = dis_upd;
        policy.update_check_detail = upd_det;

        // If any hive/value was unreadable, retention limits fail safe (unset) so deletion is never triggered.
        if policy.unreadable {
            policy.history_max_items = None;
            policy.history_max_bytes = None;
            policy.history_max_items_detail = PolicyField {
                state: LimitPolicyState::Unreadable,
                source: unreadable_hive,
            };
            policy.history_max_megabytes_detail = PolicyField {
                state: LimitPolicyState::Unreadable,
                source: unreadable_hive,
            };
            return policy;
        }

        // Evaluate numeric retention limits: lower valid value wins; invalid is ignored & recorded.
        let eval_limit = |getter: fn(&RawPolicyKey) -> RawPolicyValue,
                          min: u32,
                          max: u32,
                          val_name: &'static str,
                          push_inv: &mut dyn FnMut(&'static str)|
         -> (Option<u64>, PolicyField<LimitPolicyState>) {
            let mut best: Option<(u64, PolicyHive)> = None;
            let mut invalid_src: Option<PolicyHive> = None;

            for &(hive, raw) in entries {
                match getter(&raw) {
                    RawPolicyValue::Absent => {}
                    RawPolicyValue::Dword(v) if (min..=max).contains(&v) => {
                        let v64 = u64::from(v);
                        match best {
                            None => best = Some((v64, hive)),
                            Some((cur, _)) if v64 < cur => best = Some((v64, hive)),
                            Some(_) => {}
                        }
                    }
                    RawPolicyValue::Dword(_) | RawPolicyValue::Other => {
                        push_inv(val_name);
                        if invalid_src.is_none() {
                            invalid_src = Some(hive);
                        }
                    }
                    RawPolicyValue::ReadError => {}
                }
            }

            if let Some((v, src)) = best {
                (
                    Some(v),
                    PolicyField {
                        state: LimitPolicyState::Valid(v),
                        source: Some(src),
                    },
                )
            } else if let Some(src) = invalid_src {
                (
                    None,
                    PolicyField {
                        state: LimitPolicyState::Invalid,
                        source: Some(src),
                    },
                )
            } else {
                (
                    None,
                    PolicyField {
                        state: LimitPolicyState::Off,
                        source: None,
                    },
                )
            }
        };

        let (max_items, items_det) = eval_limit(
            |r| r.history_max_items,
            HISTORY_MAX_ITEMS_MIN,
            HISTORY_MAX_ITEMS_MAX,
            VAL_HISTORY_MAX_ITEMS,
            &mut push_invalid,
        );
        let (max_mb, mb_det) = eval_limit(
            |r| r.history_max_megabytes,
            HISTORY_MAX_MEGABYTES_MIN,
            HISTORY_MAX_MEGABYTES_MAX,
            VAL_HISTORY_MAX_MEGABYTES,
            &mut push_invalid,
        );

        policy.history_max_items = max_items;
        policy.history_max_items_detail = items_det;
        policy.history_max_bytes = max_mb.map(|mb| mb.saturating_mul(1024 * 1024));
        policy.history_max_megabytes_detail = mb_det;
        policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disable_values_table_covers_every_raw_variant_and_hive_or() {
        let cases: &[(RawPolicyValue, bool, bool, bool)] = &[
            // (raw, expected_disabled, expected_invalid, expected_unreadable)
            (RawPolicyValue::Absent, false, false, false),
            (RawPolicyValue::Dword(0), false, false, false),
            (RawPolicyValue::Dword(1), true, false, false),
            (RawPolicyValue::Dword(2), true, false, false),
            (RawPolicyValue::Dword(u32::MAX), true, false, false),
            (RawPolicyValue::Other, true, true, false),
            (RawPolicyValue::ReadError, true, false, true),
        ];

        for &(raw_val, exp_dis, exp_inv, exp_unr) in cases {
            // Test each of the four Disable* fields individually.
            let k_share = RawPolicyKey {
                disable_sharing: raw_val,
                ..Default::default()
            };
            let p_share = Policy::from_hives(&[(PolicyHive::Hklm, k_share)]);
            assert_eq!(p_share.disable_sharing, exp_dis, "sharing {raw_val:?}");
            assert_eq!(
                p_share.unreadable, exp_unr,
                "sharing unreadable {raw_val:?}"
            );
            assert_eq!(
                p_share.invalid.contains(&VAL_DISABLE_SHARING),
                exp_inv,
                "sharing invalid {raw_val:?}"
            );
            if exp_unr {
                assert!(p_share.disable_agent_server);
                assert!(p_share.disable_cli);
                assert!(p_share.disable_update_check);
                assert_eq!(p_share.history_max_items, None);
                assert_eq!(p_share.history_max_bytes, None);
            } else {
                assert!(!p_share.disable_agent_server);
                assert!(!p_share.disable_cli);
                assert!(!p_share.disable_update_check);
            }

            let k_agent = RawPolicyKey {
                disable_agent_server: raw_val,
                ..Default::default()
            };
            let p_agent = Policy::from_hives(&[(PolicyHive::Hkcu, k_agent)]);
            assert_eq!(p_agent.disable_agent_server, exp_dis);
            assert_eq!(p_agent.agent_server_disabled(), exp_dis);
            assert_eq!(p_agent.invalid.contains(&VAL_DISABLE_AGENT_SERVER), exp_inv);

            let k_cli = RawPolicyKey {
                disable_cli: raw_val,
                ..Default::default()
            };
            let p_cli = Policy::from_hives(&[(PolicyHive::Hklm, k_cli)]);
            assert_eq!(p_cli.disable_cli, exp_dis);
            // DisableCli implies agent server is disabled.
            assert_eq!(p_cli.agent_server_disabled(), exp_dis);
            assert_eq!(p_cli.invalid.contains(&VAL_DISABLE_CLI), exp_inv);

            let k_upd = RawPolicyKey {
                disable_update_check: raw_val,
                ..Default::default()
            };
            let p_upd = Policy::from_hives(&[(PolicyHive::Hkcu, k_upd)]);
            assert_eq!(p_upd.disable_update_check, exp_dis);
            assert_eq!(p_upd.invalid.contains(&VAL_DISABLE_UPDATE_CHECK), exp_inv);
        }

        // OR across HKLM and HKCU: most restrictive hive wins; HKLM wins as source on tie.
        let hklm_off = RawPolicyKey {
            disable_sharing: RawPolicyValue::Dword(0),
            disable_update_check: RawPolicyValue::Dword(1),
            ..Default::default()
        };
        let hkcu_on = RawPolicyKey {
            disable_sharing: RawPolicyValue::Dword(1),
            disable_update_check: RawPolicyValue::Dword(1),
            ..Default::default()
        };
        let combined =
            Policy::from_hives(&[(PolicyHive::Hklm, hklm_off), (PolicyHive::Hkcu, hkcu_on)]);
        assert!(combined.disable_sharing);
        assert_eq!(combined.sharing_detail.source, Some(PolicyHive::Hkcu));
        assert!(combined.disable_update_check);
        assert_eq!(combined.update_check_detail.source, Some(PolicyHive::Hklm));
        assert!(combined.any());
    }

    #[test]
    fn key_read_error_fails_closed_on_disables_and_fails_safe_on_history_limits() {
        let hklm_err = RawPolicyKey {
            key_read_error: true,
            ..Default::default()
        };
        let hkcu_valid = RawPolicyKey {
            history_max_items: RawPolicyValue::Dword(100),
            history_max_megabytes: RawPolicyValue::Dword(256),
            ..Default::default()
        };
        let p = Policy::from_hives(&[(PolicyHive::Hklm, hklm_err), (PolicyHive::Hkcu, hkcu_valid)]);
        assert!(p.unreadable);
        assert!(p.any());
        assert!(p.disable_sharing);
        assert!(p.disable_agent_server);
        assert!(p.disable_cli);
        assert!(p.disable_update_check);
        assert_eq!(p.history_max_items, None);
        assert_eq!(p.history_max_bytes, None);
        assert_eq!(p.sharing_detail.state, BoolPolicyState::Unreadable);
        assert_eq!(p.sharing_detail.source, Some(PolicyHive::Hklm));
        assert_eq!(
            p.history_max_items_detail.state,
            LimitPolicyState::Unreadable
        );
        assert_eq!(
            p.history_max_megabytes_detail.state,
            LimitPolicyState::Unreadable
        );
    }

    #[test]
    fn history_limit_ranges_and_cross_hive_min_and_invalid_never_lowers() {
        // Items boundary cases: 9 invalid, 10 valid, 100000 valid, 100001 invalid.
        for &(val, expected) in &[
            (0u32, None),
            (9, None),
            (10, Some(10u64)),
            (100_000, Some(100_000)),
            (100_001, None),
            (u32::MAX, None),
        ] {
            let k = RawPolicyKey {
                history_max_items: RawPolicyValue::Dword(val),
                ..Default::default()
            };
            let p = Policy::from_hives(&[(PolicyHive::Hklm, k)]);
            assert_eq!(p.history_max_items, expected, "items={val}");
            assert_eq!(
                p.invalid.contains(&VAL_HISTORY_MAX_ITEMS),
                expected.is_none(),
                "items invalid={val}"
            );
            if let Some(exp_v) = expected {
                assert_eq!(
                    p.history_max_items_detail.state,
                    LimitPolicyState::Valid(exp_v)
                );
                assert!(p.any());
            } else {
                assert_eq!(p.history_max_items_detail.state, LimitPolicyState::Invalid);
                assert!(!p.any());
            }
        }

        // Megabytes boundary cases: 63 invalid, 64 valid, 1048576 valid, 1048577 invalid.
        for &(val, expected_mb) in &[
            (0u32, None),
            (63, None),
            (64, Some(64u64)),
            (1_048_576, Some(1_048_576)),
            (1_048_577, None),
            (u32::MAX, None),
        ] {
            let k = RawPolicyKey {
                history_max_megabytes: RawPolicyValue::Dword(val),
                ..Default::default()
            };
            let p = Policy::from_hives(&[(PolicyHive::Hkcu, k)]);
            assert_eq!(
                p.history_max_bytes,
                expected_mb.map(|mb| mb * 1024 * 1024),
                "mb={val}"
            );
            assert_eq!(
                p.invalid.contains(&VAL_HISTORY_MAX_MEGABYTES),
                expected_mb.is_none(),
                "mb invalid={val}"
            );
        }

        // Wrong type on limits is ignored and never lowers user limits.
        let wrong = RawPolicyKey {
            history_max_items: RawPolicyValue::Other,
            history_max_megabytes: RawPolicyValue::Other,
            ..Default::default()
        };
        let p_wrong = Policy::from_hives(&[(PolicyHive::Hklm, wrong)]);
        assert_eq!(p_wrong.history_max_items, None);
        assert_eq!(p_wrong.history_max_bytes, None);
        assert_eq!(
            p_wrong.invalid,
            vec![VAL_HISTORY_MAX_ITEMS, VAL_HISTORY_MAX_MEGABYTES]
        );
        let eff_wrong = p_wrong.effective_history_limits(false, 250, 500 << 20);
        assert!(!eff_wrong.enabled);
        assert_eq!(eff_wrong.items, u64::MAX);
        assert_eq!(eff_wrong.bytes, u64::MAX);
        let eff_wrong_on = p_wrong.effective_history_limits(true, 250, 500 << 20);
        assert!(eff_wrong_on.enabled);
        assert_eq!(eff_wrong_on.items, 250);
        assert_eq!(eff_wrong_on.bytes, 500 << 20);

        // Lower valid value wins across HKLM and HKCU.
        let hklm = RawPolicyKey {
            history_max_items: RawPolicyValue::Dword(500),
            history_max_megabytes: RawPolicyValue::Dword(128),
            ..Default::default()
        };
        let hkcu = RawPolicyKey {
            history_max_items: RawPolicyValue::Dword(200),
            history_max_megabytes: RawPolicyValue::Dword(512),
            ..Default::default()
        };
        let p_min = Policy::from_hives(&[(PolicyHive::Hklm, hklm), (PolicyHive::Hkcu, hkcu)]);
        assert_eq!(p_min.history_max_items, Some(200));
        assert_eq!(
            p_min.history_max_items_detail.source,
            Some(PolicyHive::Hkcu)
        );
        assert_eq!(p_min.history_max_bytes, Some(128 * 1024 * 1024));
        assert_eq!(
            p_min.history_max_megabytes_detail.source,
            Some(PolicyHive::Hklm)
        );
    }

    #[test]
    fn effective_history_limits_min_math_and_forced_retention() {
        let policy_both = Policy::from_hives(&[(
            PolicyHive::Hklm,
            RawPolicyKey {
                history_max_items: RawPolicyValue::Dword(50),
                history_max_megabytes: RawPolicyValue::Dword(200),
                ..Default::default()
            },
        )]);
        let policy_items_1000 = Policy::from_hives(&[(
            PolicyHive::Hklm,
            RawPolicyKey {
                history_max_items: RawPolicyValue::Dword(1000),
                ..Default::default()
            },
        )]);
        let policy_bytes_only = Policy::from_hives(&[(
            PolicyHive::Hklm,
            RawPolicyKey {
                history_max_megabytes: RawPolicyValue::Dword(128),
                ..Default::default()
            },
        )]);
        let empty = Policy::default();
        assert!(!empty.any());

        // Table: (name, policy, user_enabled, user_items, user_bytes, exp_enabled, exp_forced, exp_items, exp_bytes)
        let cases = [
            (
                "user off + stale user items 100 + policy items 1000 -> 1000, bytes no limit",
                &policy_items_1000,
                false,
                100,
                50 << 20,
                true,
                true,
                1000,
                u64::MAX,
            ),
            (
                "user off + policy only on bytes -> items no limit, bytes 128 MiB",
                &policy_bytes_only,
                false,
                100,
                50 << 20,
                true,
                true,
                u64::MAX,
                128 << 20,
            ),
            (
                "user off + both policy dims -> stale user lower bytes ignored",
                &policy_both,
                false,
                500,
                100 << 20,
                true,
                true,
                50,
                200 << 20,
            ),
            (
                "user on + lower user items and higher user bytes -> keeps lower user items, caps bytes",
                &policy_both,
                true,
                25,
                1000 << 20,
                true,
                false,
                25,
                200 << 20,
            ),
            (
                "user on + lower user values on both dims -> user values win",
                &policy_both,
                true,
                20,
                100 << 20,
                true,
                false,
                20,
                100 << 20,
            ),
            (
                "user off + no policy -> disabled, both dims no limit",
                &empty,
                false,
                250,
                500 << 20,
                false,
                false,
                u64::MAX,
                u64::MAX,
            ),
            (
                "user on + no policy -> user values unchanged",
                &empty,
                true,
                250,
                500 << 20,
                true,
                false,
                250,
                500 << 20,
            ),
        ];

        for (name, p, u_en, u_i, u_b, exp_en, exp_forced, exp_i, exp_b) in cases {
            let eff = p.effective_history_limits(u_en, u_i, u_b);
            assert_eq!(eff.enabled, exp_en, "{name}: enabled");
            assert_eq!(eff.forced_on, exp_forced, "{name}: forced_on");
            assert_eq!(eff.items, exp_i, "{name}: items");
            assert_eq!(eff.bytes, exp_b, "{name}: bytes");
        }
    }

    #[test]
    fn hklm_restriction_with_unreadable_hkcu_attributes_each_hive_and_disables_history_limits() {
        let hklm = RawPolicyKey {
            disable_sharing: RawPolicyValue::Dword(1),
            history_max_items: RawPolicyValue::Dword(500),
            history_max_megabytes: RawPolicyValue::Dword(256),
            ..Default::default()
        };
        let hkcu = RawPolicyKey {
            key_read_error: true,
            ..Default::default()
        };
        let p = Policy::from_hives(&[(PolicyHive::Hklm, hklm), (PolicyHive::Hkcu, hkcu)]);
        assert!(p.unreadable);
        assert!(p.any());
        // Valid HKLM restriction keeps state=on, source=HKLM (never blamed as unreadable).
        assert!(p.disable_sharing);
        assert_eq!(p.sharing_detail.state, BoolPolicyState::On);
        assert_eq!(p.sharing_detail.source, Some(PolicyHive::Hklm));
        // Restrictions absent in HKLM fail closed as unreadable from HKCU.
        assert!(p.disable_agent_server);
        assert_eq!(p.agent_server_detail.state, BoolPolicyState::Unreadable);
        assert_eq!(p.agent_server_detail.source, Some(PolicyHive::Hkcu));
        assert!(p.disable_cli);
        assert_eq!(p.cli_detail.state, BoolPolicyState::Unreadable);
        assert_eq!(p.cli_detail.source, Some(PolicyHive::Hkcu));
        assert!(p.disable_update_check);
        assert_eq!(p.update_check_detail.state, BoolPolicyState::Unreadable);
        assert_eq!(p.update_check_detail.source, Some(PolicyHive::Hkcu));
        // Valid HKLM History limits are turned off because HKCU was unreadable (fail safe).
        assert_eq!(p.history_max_items, None);
        assert_eq!(p.history_max_bytes, None);
        assert_eq!(
            p.history_max_items_detail.state,
            LimitPolicyState::Unreadable
        );
        assert_eq!(p.history_max_items_detail.source, Some(PolicyHive::Hkcu));
        assert_eq!(
            p.history_max_megabytes_detail.state,
            LimitPolicyState::Unreadable
        );
        assert_eq!(
            p.history_max_megabytes_detail.source,
            Some(PolicyHive::Hkcu)
        );
    }
}
