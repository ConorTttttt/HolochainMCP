//! Loads and validates version and environment profiles.
//!
//! One process loads one profile at launch. A profile that mixes environments,
//! such as a rehearsal profile holding the live link domain, never loads.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The profile used when none is named.
pub const DEFAULT_PROFILE: &str = "unyt-1.0";

/// How long a person has to approve a write, unless the profile says otherwise.
const APPROVAL_SECONDS: u32 = 60 * 60;
const MAX_APPROVAL_SECONDS: u32 = 24 * 60 * 60;
/// Unyt's coordinator zome.
const UNYT_ZOME: &str = "transactor";
/// The only functions of Unyt's zome that a key or tool may call: its reads, as the
/// shipped profiles grant them. An allowlist, so a function that Unyt adds later is
/// refused until someone reviews it. Matched by zome name, `transactor`, whatever the
/// role or hApp.
pub const UNYT_READS: [&str; 18] = [
    "get_actionable_transactions",
    "get_all_lane",
    "get_all_smart_agreements",
    "get_chain_standing",
    "get_code_template",
    "get_code_templates_by_folder",
    "get_current_global_definition",
    "get_global_units_details",
    "get_history",
    "get_latest_conversion_sheet",
    "get_ledger",
    "get_my_current_applied_credit_limit",
    "get_parked_spend",
    "get_smart_agreement",
    "get_status",
    "get_transaction",
    "hdk_get",
    "whoami",
];
/// Every other function of the pinned Unyt release, each reviewed and refused. Some only
/// read, but no tool needs them. Nothing is allowed or refused because of this list:
/// `cargo xtask check-pins` compares both lists with the pinned source, so that a
/// function which nobody has classified stops an upgrade.
pub const UNYT_REFUSED: [&str; 95] = [
    "__forward_transfer_in_request",
    "__listening_for_transfer_in_request",
    "__notify_user_of_transfer_in_request",
    "__unyt_bridging_n2_oracle_deposit",
    "accept_paying_parked_invoice",
    "add_global_units",
    "check_agent_exists",
    "check_validation_receipts",
    "close_agent_chain",
    "create_accept",
    "create_code_template",
    "create_collect_from_rave",
    "create_commit_to_proposal",
    "create_commitment",
    "create_conversion_table",
    "create_counter_proposal",
    "create_data_blob",
    "create_doc_def",
    "create_parked_link",
    "create_parked_spend",
    "create_proposal",
    "create_receipt_for_accept",
    "create_receipt_from_rave",
    "create_reclaim_balance",
    "create_reject_proposal",
    "create_smart_agreement",
    "drop_off_fees",
    "execute_rave",
    "get_actionable_transactions_for_agent",
    "get_agent_state",
    "get_agent_summary",
    "get_agreement_bundle",
    "get_all_agents",
    "get_all_conversion_sheets",
    "get_all_my_data_blobs",
    "get_all_my_doc_defs",
    "get_all_my_nameable_units",
    "get_all_my_rated_units_links",
    "get_all_my_smart_agreements",
    "get_all_notification_links",
    "get_alliance_snapshot",
    "get_code_template_all_versions",
    "get_code_template_for_smart_agreements",
    "get_code_templates_lib",
    "get_code_templates_lib_all",
    "get_data_blob",
    "get_data_blobs_for_doc_def",
    "get_doc_def",
    "get_incoming_raves",
    "get_lane_definitions_in_force",
    "get_latest_global_definition",
    "get_migration_close_state",
    "get_my_code_templates",
    "get_opened_agreement_state",
    "get_parked_link_standing",
    "get_parked_links_by_ea",
    "get_project_bundle",
    "get_raves_for_smart_agreement",
    "get_recovered_commitments",
    "get_requests_to_execute_agreements",
    "get_smart_agreement_all_versions",
    "get_smart_agreements_for_code_template",
    "get_smart_agreements_with_versions",
    "get_sorted_requests_to_spend",
    "hdk_get_details",
    "hdk_must_get_action",
    "hdk_must_get_entry",
    "hdk_must_get_valid_record",
    "ignore_notification",
    "init",
    "initialize_global_definition",
    "initialize_lane",
    "initiate_credit_check",
    "notary_attest_close",
    "notary_check_closing_summary",
    "post_commit",
    "prepare_closing_summary",
    "preview_migration_state",
    "read_close_stretch",
    "recv_remote_signal",
    "request_close_check",
    "schedule_unyt_bridging_n1_collect_withdrawals",
    "search_code_template",
    "search_data_blob",
    "search_smart_agreement",
    "sign",
    "trigger_transfer_in_request",
    "unyt_bridging_n2_initiate_deposit",
    "update_code_template",
    "update_data_blob",
    "update_lane_basic_properties",
    "update_lane_definition",
    "update_smart_agreement",
    "update_unit_def",
    "verify_if_migrated",
];
/// Its functions that spend, and `sign`, which signs any JSON with the agent's key.
/// Refused by [`UNYT_READS`] already; listed for a clearer reason.
const UNYT_SPENDS: [&str; 5] = [
    "create_commitment",
    "create_parked_spend",
    "create_proposal",
    "execute_rave",
    "sign",
];

/// Where a profile's network lives. Each value has its own Unyt link target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Sandbox,
    Rehearsal,
    Live,
}

impl Environment {
    pub const ALL: [Self; 3] = [Self::Sandbox, Self::Rehearsal, Self::Live];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Rehearsal => "rehearsal",
            Self::Live => "live",
        }
    }

    /// The only link base this environment accepts.
    pub fn link_base(self) -> &'static str {
        match self {
            Self::Sandbox => "unyt-app-dev://",
            Self::Rehearsal => "https://link.unyt.dev",
            Self::Live => "https://link.unyt.co",
        }
    }
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("no profile named `{name}`: {searched}")]
    NotFound { name: String, searched: String },
    #[error("cannot read profile {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot parse profile: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid value for `{field}`: {reason}")]
    Invalid { field: String, reason: String },
    /// The profile names a target that belongs to another environment.
    #[error("a {environment} profile must use link_base `{expected}`, not `{found}`")]
    EnvironmentMismatch {
        environment: Environment,
        expected: &'static str,
        found: String,
    },
}

/// A validated profile. The only ways to obtain one run [`Profile::parse`].
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct Profile {
    pub profile: Identity,
    pub toolchain: Toolchain,
    pub library: Library,
    pub unyt: Option<Unyt>,
    pub grant: Option<Grant>,
    pub limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    profile: Identity,
    toolchain: Toolchain,
    library: Library,
    unyt: Option<Unyt>,
    grant: Option<Grant>,
    #[serde(default)]
    limits: Limits,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub name: String,
    pub environment: Environment,
    /// Conductor version.
    pub holochain: String,
    pub holochain_client: String,
    pub rave_engine: String,
}

/// Command-line tools expected beside the conductor.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Toolchain {
    pub hc: String,
    pub lair_keystore: String,
    pub rustc: String,
}

/// Source pins that the documentation index is built from.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub hdk: String,
    pub hdi: String,
    /// Full commit hash.
    pub unyt_app: String,
    /// Full commit hash.
    pub smart_agreement_library: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Unyt {
    /// Must match the running cell. Optional in the sandbox only, because each
    /// local network has a new hash.
    pub dna_hash: Option<String>,
    pub link_base: String,
    /// DNA hashes of live networks. A sandbox or rehearsal profile that names one, here
    /// or in a draft, is refused, so a rehearsal can never draft a link to real money.
    #[serde(default)]
    pub live_dna_hashes: Vec<String>,
}

impl Unyt {
    /// Whether `hash` is a live network that this profile has been told about.
    pub fn is_live_network(&self, hash: &str) -> bool {
        self.live_dna_hashes.iter().any(|live| live == hash)
    }
}

/// What `hctk grant create` asks the conductor to allow. Nothing else can add a
/// function, so the scope of a key is what a reviewed file says.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// The installed app, unless it is named on the command line.
    pub app_id: Option<String>,
    /// Role name from the hApp manifest.
    pub role: String,
    /// Zome name to the functions that the key may call. Reads only.
    pub functions: BTreeMap<String, Vec<String>>,
    /// Zome name to the functions that a second key may call, once a person has
    /// approved each call. Never on a live profile.
    #[serde(default)]
    pub write_functions: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Use [`Profile::drafts_allowed`], which applies the environment's default.
    pub allow_drafts: Option<bool>,
    #[serde(default)]
    pub payees: Vec<String>,
    /// Unit symbol to exact decimal string.
    #[serde(default)]
    pub max_per_draft: BTreeMap<String, String>,
    /// Use [`Profile::approval_lifetime`], which applies the default.
    pub approval_seconds: Option<u32>,
}

impl Profile {
    /// Parses and validates a profile.
    pub fn parse(text: &str) -> Result<Self, ProfileError> {
        let raw: RawProfile = toml::from_str(text)?;
        let profile = Self {
            profile: raw.profile,
            toolchain: raw.toolchain,
            library: raw.library,
            unyt: raw.unyt,
            grant: raw.grant,
            limits: raw.limits,
        };
        profile.validate()?;
        Ok(profile)
    }

    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let text = std::fs::read_to_string(path).map_err(|source| ProfileError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text)
    }

    /// Loads a profile by path (`./my.toml`) or by name (`unyt-1.0`).
    ///
    /// A name is looked up in the `profiles/` directory under [`find_home`].
    pub fn resolve(name_or_path: &str) -> Result<Self, ProfileError> {
        Self::load(&Self::locate(name_or_path)?)
    }

    /// The file that [`Profile::resolve`] reads.
    pub fn locate(name_or_path: &str) -> Result<PathBuf, ProfileError> {
        if name_or_path.contains(std::path::MAIN_SEPARATOR) || name_or_path.ends_with(".toml") {
            return Ok(name_or_path.into());
        }
        let Some(home) = find_home() else {
            return Err(ProfileError::NotFound {
                name: name_or_path.to_owned(),
                searched: "no `profiles` directory here or above; set HCTK_HOME or pass a path"
                    .to_owned(),
            });
        };
        let path = home.join("profiles").join(format!("{name_or_path}.toml"));
        if !path.is_file() {
            return Err(ProfileError::NotFound {
                name: name_or_path.to_owned(),
                searched: format!("{} does not exist", path.display()),
            });
        }
        Ok(path)
    }

    pub fn name(&self) -> &str {
        &self.profile.name
    }

    pub fn environment(&self) -> Environment {
        self.profile.environment
    }

    /// Drafts are on by default, except on a live profile, which must opt in.
    pub fn drafts_allowed(&self) -> bool {
        self.limits
            .allow_drafts
            .unwrap_or(self.environment() != Environment::Live)
    }

    pub fn approval_lifetime(&self) -> Duration {
        let seconds = self.limits.approval_seconds.unwrap_or(APPROVAL_SECONDS);
        Duration::from_secs(seconds.into())
    }

    /// Where this environment's credentials, approvals and audit log are kept:
    /// `$XDG_STATE_HOME/hctk/<environment>`. `None` if there is no home directory.
    pub fn state_dir(&self) -> Option<PathBuf> {
        let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        let state = set("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/state")))?;
        Some(state.join("hctk").join(self.environment().as_str()))
    }

    fn validate(&self) -> Result<(), ProfileError> {
        let id = &self.profile;
        let name_ok = !id.name.is_empty()
            && id
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
        if !name_ok {
            return Err(invalid(
                "profile.name",
                "use letters, digits, `-`, `_` and `.` only",
            ));
        }
        for (field, value) in [
            ("profile.holochain", &id.holochain),
            ("profile.holochain_client", &id.holochain_client),
            ("profile.rave_engine", &id.rave_engine),
            ("toolchain.hc", &self.toolchain.hc),
            ("toolchain.lair_keystore", &self.toolchain.lair_keystore),
            ("toolchain.rustc", &self.toolchain.rustc),
            ("library.hdk", &self.library.hdk),
            ("library.hdi", &self.library.hdi),
        ] {
            exact_version(field, value)?;
        }
        for (field, value) in [
            ("library.unyt_app", &self.library.unyt_app),
            (
                "library.smart_agreement_library",
                &self.library.smart_agreement_library,
            ),
        ] {
            if value.len() != 40 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(invalid(field, "expected a full 40-character commit hash"));
            }
        }
        if let Some(unyt) = &self.unyt {
            let environment = id.environment;
            // Compared whole, so a lookalike such as `link.unyt.co.example` fails.
            if unyt.link_base != environment.link_base() {
                return Err(ProfileError::EnvironmentMismatch {
                    environment,
                    expected: environment.link_base(),
                    found: unyt.link_base.clone(),
                });
            }
            for hash in &unyt.live_dna_hashes {
                holo_hash_text("unyt.live_dna_hashes", hash, "uhC0k")?;
            }
            match &unyt.dna_hash {
                Some(hash) => {
                    holo_hash_text("unyt.dna_hash", hash, "uhC0k")?;
                    if environment != Environment::Live && unyt.is_live_network(hash) {
                        return Err(invalid(
                            "unyt.dna_hash",
                            &format!(
                                "a {environment} profile cannot use the DNA hash of a live network"
                            ),
                        ));
                    }
                }
                None if environment != Environment::Sandbox => {
                    return Err(invalid(
                        "unyt.dna_hash",
                        "required on rehearsal and live profiles",
                    ));
                }
                None => {}
            }
        }
        if let Some(grant) = &self.grant {
            identifier("grant.role", &grant.role)?;
            if grant.functions.is_empty() {
                return Err(invalid("grant.functions", "list at least one function"));
            }
            check_functions("grant.functions", &grant.functions, false)?;
            check_functions("grant.write_functions", &grant.write_functions, true)?;
            if !grant.write_functions.is_empty() && id.environment == Environment::Live {
                return Err(invalid(
                    "grant.write_functions",
                    "a live profile cannot hold a key that writes",
                ));
            }
            for (zome, writes) in &grant.write_functions {
                let reads = grant.functions.get(zome).into_iter().flatten();
                if let Some(both) = reads.into_iter().find(|read| writes.contains(read)) {
                    return Err(invalid(
                        "grant.write_functions",
                        &format!("`{zome}.{both}` is also in grant.functions, which is for reads"),
                    ));
                }
            }
        }
        if let Some(seconds) = self.limits.approval_seconds {
            if !(1..=MAX_APPROVAL_SECONDS).contains(&seconds) {
                return Err(invalid(
                    "limits.approval_seconds",
                    &format!("expected 1 to {MAX_APPROVAL_SECONDS}"),
                ));
            }
        }
        for payee in &self.limits.payees {
            holo_hash_text("limits.payees", payee, "uhCAk")?;
        }
        for (unit, amount) in &self.limits.max_per_draft {
            positive_decimal(&format!("limits.max_per_draft.{unit}"), amount)?;
        }
        Ok(())
    }
}

/// Why no key or tool may have this function, whatever a profile or manifest says.
///
/// Unyt payments are submitted by a person in Unyt's own app, and never through an
/// approval here. So nothing that writes to Unyt's zome can be approved, and nothing
/// that spends or signs can pass as a read.
pub fn forbidden(zome: &str, function: &str, write: bool) -> Option<&'static str> {
    if zome != UNYT_ZOME {
        return None;
    }
    if UNYT_SPENDS.contains(&function) {
        return Some("it can spend or sign for the agent, which only the Unyt app may do");
    }
    if write {
        return Some("nothing here may write to Unyt. Use the Unyt app");
    }
    if !UNYT_READS.contains(&function) {
        return Some(
            "it is not one of the reviewed reads of Unyt's `transactor` zome, and anything \
             else may change the chain. Use the Unyt app",
        );
    }
    None
}

fn check_functions(
    field: &str,
    zomes: &BTreeMap<String, Vec<String>>,
    write: bool,
) -> Result<(), ProfileError> {
    for (zome, functions) in zomes {
        let field = format!("{field}.{zome}");
        identifier(&field, zome)?;
        if functions.is_empty() {
            return Err(invalid(&field, "list at least one function"));
        }
        for function in functions {
            identifier(&field, function)?;
            if let Some(reason) = forbidden(zome, function, write) {
                return Err(invalid(
                    &field,
                    &format!("`{function}` is refused: {reason}"),
                ));
            }
        }
    }
    Ok(())
}

/// The directory that holds `profiles/` and the built index: `HCTK_HOME` if it
/// is set, otherwise the nearest directory at or above the current one.
pub fn find_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HCTK_HOME").filter(|v| !v.is_empty()) {
        return Some(home.into());
    }
    let cwd = std::env::current_dir().ok()?;
    cwd.ancestors()
        .find(|dir| dir.join("profiles").is_dir())
        .map(Path::to_owned)
}

fn invalid(field: &str, reason: &str) -> ProfileError {
    ProfileError::Invalid {
        field: field.to_owned(),
        reason: reason.to_owned(),
    }
}

/// A role, zome or function name. There are no wildcards.
fn identifier(field: &str, value: &str) -> Result<(), ProfileError> {
    let ok = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(invalid(field, &format!("`{value}` is not a plain name")))
    }
}

/// Accepts `1.2.3` only. Ranges and pre-releases are not pins.
fn exact_version(field: &str, value: &str) -> Result<(), ProfileError> {
    let mut parts = 0;
    let numeric = value.split('.').all(|part| {
        parts += 1;
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
    });
    if numeric && parts == 3 {
        Ok(())
    } else {
        Err(invalid(field, "expected an exact version such as `0.7.2`"))
    }
}

/// Checks the shape of a hash. The conductor client verifies the checksum.
fn holo_hash_text(field: &str, value: &str, prefix: &str) -> Result<(), ProfileError> {
    let shape_ok = value.len() == 53
        && value.starts_with(prefix)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if shape_ok {
        Ok(())
    } else {
        Err(invalid(
            field,
            &format!("expected `{prefix}` followed by 48 characters"),
        ))
    }
}

fn positive_decimal(field: &str, value: &str) -> Result<(), ProfileError> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let well_formed = match value.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(value),
    };
    if well_formed && value.bytes().any(|b| (b'1'..=b'9').contains(&b)) {
        Ok(())
    } else {
        Err(invalid(
            field,
            "expected a decimal string above zero, such as \"50\"",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = include_str!("../../../profiles/unyt-1.0.toml");
    const SECONDARY: &str = include_str!("../../../profiles/holochain-0.7.2.toml");
    const DNA: &str = "uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw";

    fn with(environment: &str, link_base: &str, dna: bool) -> Result<Profile, ProfileError> {
        let dna = if dna {
            format!("dna_hash = \"{DNA}\"\n")
        } else {
            String::new()
        };
        Profile::parse(
            &BASE
                .replace("\"sandbox\"", &format!("\"{environment}\""))
                .replace(
                    "link_base = \"unyt-app-dev://\"",
                    &format!("{dna}link_base = \"{link_base}\""),
                ),
        )
    }

    #[test]
    fn every_reviewed_unyt_read_loads_and_nothing_else_does() {
        let with = |function: &str| {
            let reads = format!("[grant.functions]\ntransactor = [\"{function}\"]\n\n[limits]");
            let start = BASE.find("[grant.functions]").unwrap();
            let end = BASE.find("[limits]").unwrap();
            format!(
                "{}{reads}{}",
                &BASE[..start],
                &BASE[end + "[limits]".len()..]
            )
        };
        for read in UNYT_READS {
            Profile::parse(&with(read)).unwrap_or_else(|e| panic!("{read}: {e}"));
        }
        // Each of these changes the chain, and the old denylist let them pass as reads.
        for write in [
            "create_accept",
            "create_commit_to_proposal",
            "accept_paying_parked_invoice",
            "create_parked_link",
            "close_agent_chain",
            "create_reject",
            "a_function_unyt_adds_next_year",
        ] {
            let error = Profile::parse(&with(write)).unwrap_err().to_string();
            assert!(
                error.contains("not one of the reviewed reads"),
                "{write}: {error}"
            );
        }
        // The shipped grants are exactly the allowlist.
        let shipped = &Profile::parse(BASE).unwrap().grant.unwrap().functions["transactor"];
        let mut sorted = shipped.clone();
        sorted.sort();
        assert_eq!(sorted, UNYT_READS);
        // Every function that spends is among the refused ones.
        for function in UNYT_SPENDS {
            assert!(UNYT_REFUSED.contains(&function), "{function}");
        }
        // Another zome is the profile's own business.
        assert!(forbidden("notes", "create_accept", false).is_none());
    }

    #[test]
    fn a_rehearsal_profile_refuses_the_hash_of_a_live_network() {
        let text = |environment: &str, live: &str| {
            BASE.replace("\"sandbox\"", &format!("\"{environment}\""))
                .replace(
                    "link_base = \"unyt-app-dev://\"",
                    &format!(
                        "dna_hash = \"{DNA}\"\nlink_base = \"{}\"\nlive_dna_hashes = [{live}]",
                        match environment {
                            "live" => "https://link.unyt.co",
                            _ => "https://link.unyt.dev",
                        }
                    ),
                )
        };
        let live = format!("\"{DNA}\"");
        let error = Profile::parse(&text("rehearsal", &live))
            .unwrap_err()
            .to_string();
        assert!(error.contains("live network"), "{error}");
        // The list is for refusing, so the live profile itself may name its own network.
        Profile::parse(&text("live", &live)).unwrap();
        Profile::parse(&text("rehearsal", "")).unwrap();
        assert!(Profile::parse(&text("rehearsal", "\"uhC0kshort\"")).is_err());
    }

    #[test]
    fn shipped_profiles_load_and_share_the_library_line() {
        let base = Profile::parse(BASE).unwrap();
        let secondary = Profile::parse(SECONDARY).unwrap();
        assert_eq!(base.profile.holochain, "0.7.3");
        assert_eq!(secondary.profile.holochain, "0.7.2");
        assert_eq!(base.library.hdk, secondary.library.hdk);
        assert_eq!(base.library.unyt_app, secondary.library.unyt_app);
        assert_eq!(base.environment(), Environment::Sandbox);
    }

    #[test]
    fn shipped_grants_hold_reads_only() {
        for text in [BASE, SECONDARY] {
            let grant = Profile::parse(text).unwrap().grant.unwrap();
            let functions = &grant.functions["transactor"];
            assert_eq!((grant.functions.len(), functions.len()), (1, 18));
            // `sign` signs any JSON with the agent's key. The rest spend.
            for write in [
                "sign",
                "create_commitment",
                "create_proposal",
                "create_parked_spend",
                "execute_rave",
            ] {
                assert!(!functions.iter().any(|f| f == write), "{write}");
            }
        }
    }

    #[test]
    fn each_environment_accepts_only_its_own_link_base() {
        for environment in Environment::ALL {
            for target in Environment::ALL {
                let result = with(environment.as_str(), target.link_base(), true);
                if environment == target {
                    result.unwrap();
                } else {
                    assert!(
                        matches!(result, Err(ProfileError::EnvironmentMismatch { .. })),
                        "{environment} accepted {}",
                        target.link_base()
                    );
                }
            }
        }
    }

    #[test]
    fn lookalike_link_bases_are_refused() {
        for base in [
            "https://link.unyt.co.example.com",
            "https://link.unyt.dev@link.unyt.co",
            "http://link.unyt.co",
            "https://link.unyt.co/x",
            "HTTPS://LINK.UNYT.CO",
            "",
        ] {
            assert!(
                matches!(
                    with("live", base, true),
                    Err(ProfileError::EnvironmentMismatch { .. })
                ),
                "accepted {base:?}"
            );
        }
    }

    #[test]
    fn a_shared_network_needs_a_dna_hash() {
        assert!(matches!(
            with("rehearsal", "https://link.unyt.dev", false),
            Err(ProfileError::Invalid { field, .. }) if field == "unyt.dna_hash"
        ));
    }

    #[test]
    fn live_drafts_need_an_explicit_setting() {
        let silent = BASE.replace("allow_drafts = true", "");
        assert!(Profile::parse(&silent).unwrap().drafts_allowed());
        let live = silent.replace("\"sandbox\"", "\"live\"").replace(
            "link_base = \"unyt-app-dev://\"",
            &format!("dna_hash = \"{DNA}\"\nlink_base = \"https://link.unyt.co\""),
        );
        assert!(!Profile::parse(&live).unwrap().drafts_allowed());
    }

    #[test]
    fn write_functions_are_apart_from_reads_and_never_live_or_unyt() {
        let grant = |writes: &str| {
            let text = BASE.replace(
                "[limits]",
                &format!("[grant.write_functions]\n{writes}\n[limits]"),
            );
            Profile::parse(&text)
        };
        grant("notes = [\"create_note\"]").unwrap();
        for (writes, reason) in [
            ("transactor = [\"create_accept\"]", "Unyt app"),
            ("transactor = [\"execute_rave\"]", "spend or sign"),
            ("notes = []", "at least one"),
            ("notes = [\"*\"]", "plain name"),
        ] {
            let error = grant(writes).unwrap_err().to_string();
            assert!(error.contains(reason), "{writes}: {error}");
        }
        for never in UNYT_SPENDS {
            let text = BASE.replacen("\"whoami\"", &format!("\"{never}\""), 1);
            assert!(Profile::parse(&text).is_err(), "{never} passed as a read");
        }

        let notes = BASE.replace("transactor", "notes");
        let write = |function: &str| {
            let writes = format!("[grant.write_functions]\nnotes = [\"{function}\"]\n[limits]");
            notes.replace("[limits]", &writes)
        };
        Profile::parse(&write("create_note")).unwrap();
        let error = Profile::parse(&write("whoami")).unwrap_err().to_string();
        assert!(error.contains("also in grant.functions"), "{error}");
        let live = write("create_note")
            .replace("\"sandbox\"", "\"live\"")
            .replace(
                "link_base = \"unyt-app-dev://\"",
                &format!("dna_hash = \"{DNA}\"\nlink_base = \"https://link.unyt.co\""),
            );
        let error = Profile::parse(&live).unwrap_err().to_string();
        assert!(error.contains("live profile cannot"), "{error}");
    }

    #[test]
    fn bad_values_are_refused() {
        for (from, to) in [
            ("holochain = \"0.7.3\"", "holochain = \"^0.7\""),
            ("hc = \"0.7.3\"", "hc = \"0.7.3-rc.1\""),
            ("\"sandbox\"", "\"staging\""),
            ("[limits]", "[limits]\nunknown = 1"),
            ("[limits]", "[limits]\napproval_seconds = 0"),
            ("[limits]", "[limits]\napproval_seconds = 86401"),
            ("[limits]", "[limits]\npayees = [\"uhCAkshort\"]"),
            ("[limits]", "[limits]\nmax_per_draft = { HF = \"0.0\" }"),
            ("[limits]", "[limits]\nmax_per_draft = { HF = \"1e3\" }"),
            ("\"whoami\"", "\"*\""),
            ("\"whoami\"", "\"\""),
            ("role = \"alliance\"", "role = \"\""),
            ("name = \"unyt-1.0\"", "name = \"../x\""),
            ("5df508cf45b305ff94bf37577b9fc22d78cdf913", "5df508cf"),
        ] {
            assert!(BASE.contains(from), "test is stale: {from}");
            assert!(
                Profile::parse(&BASE.replacen(from, to, 1)).is_err(),
                "accepted {to}"
            );
        }
    }
}
