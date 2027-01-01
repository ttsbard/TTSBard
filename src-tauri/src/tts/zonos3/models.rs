//! ZONOS3 package discovery and integrity (contract §3, §8.3).
//!
//! A kit lives at `<models root>/zonos3/<package id>/` and is installed either
//! through the shared model downloader (category `zonos3`, see
//! `model_downloads.rs`) or by hand, in which case the downloader detects it
//! via the [`MARKER_FILE_NAME`] marker. Discovery never creates directories
//! and never reports readiness on its own: [`ModelDescriptor::assets_present`]
//! must be checked against the audited digests before the kit is treated as
//! usable, so external corruption surfaces as `broken`
//! (`zonos3.model_incomplete`), not as a working model.
//!
//! The kit is split into component groups with separately tracked versions
//! (contract §1.2): a compatible backbone swap keeps the `shared` and `heads`
//! files, which the downloader reuses by path + size + SHA-256 without
//! re-downloading. `steer.gguf` is intentionally absent from the mandatory set
//! — the v1 engine config does not use it, so its absence never makes a kit
//! broken. Download sources stay out of this module: nothing here registers a
//! public source until the publication audit verifies them (ROADMAP-155, 010).
//!
//! Digests and sizes come from the models audit
//! (`.work/ai/2026-12-31-zonos3/reviews/models-audit.md` §1): pinned HF
//! revision `8843977b…` for the GGUF weights and the byte-identical upstream
//! RU LACI heads. [`EngineLayout`] carries the paths of the current
//! `zonos3::EngineConfig` fields (contract §11); building the config value
//! itself lands with task 006, when the `zonos3` crate becomes a dependency.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Stable package ID (`package_id`, contract §1). The provider/registry ID is
/// [`provider_id`] = [`PROVIDER_ID_PREFIX`] + [`PACKAGE_ID`]; settings and the
/// engine registry only ever see that provider ID, so a compatible kit update
/// never invalidates a stored selection.
pub const PACKAGE_ID: &str = "zonos3-mini";
pub const PROVIDER_ID_PREFIX: &str = "local-zonos3:";
pub const DISPLAY_NAME: &str = "ZONOS3-Mini";
/// v1 synthesis language; the mandatory heads file is the RU LACI set.
pub const LANGUAGE: &str = "ru";
/// Category directory under the models root. Every catalog file path of the
/// package must start with it (`model_downloads.rs` rule), so downloads land
/// inside `<models root>/zonos3/`.
pub const CATEGORY_DIR: &str = "zonos3";
/// Manual-install marker (contract Q2): a hand-copied kit is detected by this
/// non-empty file in the package root, mirroring `config.yaml` for Pocket and
/// `manifest.json` for OCR.
pub const MARKER_FILE_NAME: &str = "zonos3.json";

/// Version of the backbone component group. Stored separately from the shared
/// groups (contract §1.2): it changes when the weights change, while shared
/// files keep their version and stay untouched on disk. Derived from the
/// pinned HF revision `8843977b1f3340c2bd8d7082692809ad5189e33c`.
pub const BACKBONE_VERSION: &str = "base-8843977b";
/// Version of the shared group (ZAC decoder + speaker encoder), same pinned
/// revision as the current backbone.
pub const SHARED_VERSION: &str = "base-8843977b";
/// Version of the RU LACI heads group, derived from the upstream ZONOS3
/// revision `9d9dfaae33f8b8303f22966e7b047fb976f261b2` the heads were
/// generated at. Valid only for the base LM (see audit §3, §4.3).
pub const HEADS_VERSION: &str = "ru-9d9dfaae";

/// Optional steering adapter. Unused by the v1 engine config, so it is not
/// part of the mandatory set and never affects [`ModelDescriptor`]; when a
/// future engine version consumes it, it becomes its own component group
/// (contract §3).
pub const OPTIONAL_STEER_RELATIVE_PATH: &str = "steering/steer.gguf";

/// Kit folder holding the selectable `.gguf` main models. The stock backbone
/// of the mandatory set lives there, so alternative main models dropped next
/// to it are discovered by the same relative location.
pub const BACKBONE_DIR: &str = "backbone";
/// File name of the stock backbone inside [`BACKBONE_DIR`]; the audited
/// mandatory file of [`FileRole::Backbone`].
pub const STOCK_BACKBONE_FILE_NAME: &str = "backbone-ptq.gguf";

/// Component group of the kit (contract §1.2, §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentGroupKind {
    Backbone,
    Shared,
    Heads,
}

impl ComponentGroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ComponentGroupKind::Backbone => "backbone",
            ComponentGroupKind::Shared => "shared",
            ComponentGroupKind::Heads => "heads",
        }
    }
}

/// Role of one kit file. [`FileRole::SpkEncoder`] marks the mandatory voice
/// cloning input (WAV → speaker embedding) and [`FileRole::LaciHeads`] the
/// mandatory RU LACI heads (contract §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRole {
    Backbone,
    Zac,
    SpkEncoder,
    LaciHeads,
}

impl FileRole {
    pub fn as_str(self) -> &'static str {
        match self {
            FileRole::Backbone => "backbone",
            FileRole::Zac => "zac",
            FileRole::SpkEncoder => "spk_encoder",
            FileRole::LaciHeads => "laci_heads",
        }
    }
}

/// Declared file of the kit: kit-root-relative path plus the audited
/// integrity reference (contract §8.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentFile {
    pub role: FileRole,
    pub relative_path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
}

/// One component group with its own version string (contract §1.2, §8.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentGroup {
    pub kind: ComponentGroupKind,
    pub version: String,
    pub files: Vec<ComponentFile>,
}

/// Paths handed to `zonos3::EngineConfig` (contract §8.3, §11). Absolute and
/// derived from the discovered kit root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineLayout {
    pub backbone: PathBuf,
    pub zac: PathBuf,
    pub spk_encoder: PathBuf,
    pub laci_heads_ru: PathBuf,
}

/// Discovered kit. Returned for an existing package directory regardless of
/// file integrity; callers distinguish `installed` from `broken` through
/// [`ModelDescriptor::assets_present`] / [`ModelDescriptor::integrity_failures`]
/// so external corruption never looks like readiness (contract §2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDescriptor {
    pub provider_id: String,
    pub package_id: String,
    /// Root of the kit: `<models root>/zonos3/<package id>`.
    pub root: PathBuf,
    pub groups: Vec<ComponentGroup>,
    pub engine_config: EngineLayout,
    /// Absolute paths of the mandatory files, in group order.
    pub asset_paths: Vec<PathBuf>,
}

/// Mandatory kit files by kit-root-relative path and role (contract §3).
/// `steer.gguf` is deliberately absent — see [`OPTIONAL_STEER_RELATIVE_PATH`].
pub const MANDATORY_FILES: [(&str, FileRole); 4] = [
    ("backbone/backbone-ptq.gguf", FileRole::Backbone),
    ("codec/zac-keep2.gguf", FileRole::Zac),
    ("speaker/spk-encoder.gguf", FileRole::SpkEncoder),
    ("laci_heads/zonos3_mini_heads_ru.json", FileRole::LaciHeads),
];

pub fn mandatory_files() -> &'static [(&'static str, FileRole)] {
    &MANDATORY_FILES
}

/// Audited integrity reference: `(path, role, sha256, size)` per kit file.
/// Digests were verified against the upstream LFS pointers and the byte-exact
/// upstream heads file (models audit §1, §11).
const INTEGRITY_FILES: [(&str, FileRole, &str, u64); 4] = [
    (
        "backbone/backbone-ptq.gguf",
        FileRole::Backbone,
        "66fceb6d73a8c30bde80249e4112bb308380ab7f3384fa11c8e4048115e4ceec",
        663_150_624,
    ),
    (
        "codec/zac-keep2.gguf",
        FileRole::Zac,
        "834e5b70b88294afc3c702a478487e0664dcc6b574c16fc6167d72444aabeafd",
        452_325_440,
    ),
    (
        "speaker/spk-encoder.gguf",
        FileRole::SpkEncoder,
        "9539f340b70be246005403b9c254732e180e85e0b3c57fb1973f0d6bc6c59bdc",
        45_385_728,
    ),
    (
        "laci_heads/zonos3_mini_heads_ru.json",
        FileRole::LaciHeads,
        "63be82dca8a36445affdfd6483f31b5f4d3c0770a37b98cb791857a91d7fea3c",
        7_573,
    ),
];

/// Group declarations with versions and integrity references, in contract
/// order (`backbone`, `shared`, `heads`).
pub fn component_groups() -> Vec<ComponentGroup> {
    let mut backbone = Vec::new();
    let mut shared = Vec::new();
    let mut heads = Vec::new();
    for (path, role, sha256, size) in INTEGRITY_FILES {
        let file = ComponentFile {
            role,
            relative_path: PathBuf::from(path),
            sha256: sha256.to_string(),
            size_bytes: size,
        };
        match role {
            FileRole::Backbone => backbone.push(file),
            FileRole::Zac | FileRole::SpkEncoder => shared.push(file),
            FileRole::LaciHeads => heads.push(file),
        }
    }
    vec![
        ComponentGroup {
            kind: ComponentGroupKind::Backbone,
            version: BACKBONE_VERSION.to_string(),
            files: backbone,
        },
        ComponentGroup {
            kind: ComponentGroupKind::Shared,
            version: SHARED_VERSION.to_string(),
            files: shared,
        },
        ComponentGroup {
            kind: ComponentGroupKind::Heads,
            version: HEADS_VERSION.to_string(),
            files: heads,
        },
    ]
}

/// The provider/registry ID (`local-zonos3:<package_id>`, contract §1).
pub fn provider_id() -> String {
    format!("{PROVIDER_ID_PREFIX}{PACKAGE_ID}")
}

/// Root of the kit below the models root.
pub fn package_root(models_root: &Path) -> PathBuf {
    models_root.join(CATEGORY_DIR).join(PACKAGE_ID)
}

/// Catalog file path for a kit-relative path: the category must be the first
/// component of every downloader-declared file (`model_downloads.rs` rule).
/// This fixes the layout the future public catalog entries must use.
pub fn catalog_relative_path(kit_relative: &str) -> String {
    format!("{CATEGORY_DIR}/{PACKAGE_ID}/{kit_relative}")
}

/// Discover the canonical [`PACKAGE_ID`] kit below `root` (the models root).
/// Returns `None` when the kit directory is missing or not a plain directory;
/// file integrity is reported through the descriptor, not through `None`.
pub fn discover_model(root: &Path) -> Option<ModelDescriptor> {
    let kit_root = package_root(root);
    let metadata = std::fs::symlink_metadata(&kit_root).ok()?;
    if is_reparse_point(&metadata) || !metadata.is_dir() {
        return None;
    }
    scan_kit(&kit_root, component_groups())
}

/// Build a descriptor by verifying `groups` against `kit_root`. Exposed for
/// tests with fixture digests; production callers use [`discover_model`].
fn scan_kit(kit_root: &Path, groups: Vec<ComponentGroup>) -> Option<ModelDescriptor> {
    let mut layout_slot: [Option<PathBuf>; 4] = [None, None, None, None];
    let mut asset_paths = Vec::new();
    for group in &groups {
        for file in &group.files {
            let path = kit_root.join(&file.relative_path);
            match file.role {
                FileRole::Backbone => layout_slot[0] = Some(path.clone()),
                FileRole::Zac => layout_slot[1] = Some(path.clone()),
                FileRole::SpkEncoder => layout_slot[2] = Some(path.clone()),
                FileRole::LaciHeads => layout_slot[3] = Some(path.clone()),
            }
            asset_paths.push(path);
        }
    }
    let [backbone, zac, spk_encoder, laci_heads_ru] = layout_slot;
    Some(ModelDescriptor {
        provider_id: provider_id(),
        package_id: PACKAGE_ID.to_string(),
        root: kit_root.to_path_buf(),
        groups,
        engine_config: EngineLayout {
            backbone: backbone?,
            zac: zac?,
            spk_encoder: spk_encoder?,
            laci_heads_ru: laci_heads_ru?,
        },
        asset_paths,
    })
}

impl ModelDescriptor {
    /// `true` when every mandatory file exists with the expected size and
    /// SHA-256. This is the `installed` gate; `false` means `broken`
    /// (`zonos3.model_incomplete`).
    pub fn assets_present(&self) -> bool {
        self.integrity_failures().is_empty()
    }

    /// Kit-relative paths of mandatory files that are missing, of the wrong
    /// size or with a mismatching digest. Empty when the kit is intact.
    pub fn integrity_failures(&self) -> Vec<PathBuf> {
        let mut failures = Vec::new();
        for group in &self.groups {
            for file in &group.files {
                let path = self.root.join(&file.relative_path);
                if !file_matches(&path, &file.sha256, file.size_bytes) {
                    failures.push(file.relative_path.clone());
                }
            }
        }
        failures
    }

    /// `true` when every file of the group passes its integrity reference.
    pub fn group_present(&self, kind: ComponentGroupKind) -> bool {
        self.groups
            .iter()
            .filter(|group| group.kind == kind)
            .all(|group| {
                group.files.iter().all(|file| {
                    file_matches(
                        &self.root.join(&file.relative_path),
                        &file.sha256,
                        file.size_bytes,
                    )
                })
            })
    }
}

/// Verify one kit file against its reference without following reparse
/// points: the size is checked from metadata first, then the digest.
fn file_matches(path: &Path, expected_sha256: &str, expected_size: u64) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if is_reparse_point(&metadata) || !metadata.is_file() || metadata.len() != expected_size {
        return false;
    }
    hash_file(path).is_some_and(|digest| digest == expected_sha256.to_ascii_lowercase())
}

fn hash_file(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut hasher = Sha256::new();
    std::io::copy(&mut reader, &mut hasher).ok()?;
    Some(hex::encode(hasher.finalize()))
}

fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "zonos3-models-{label}-{}-{stamp}",
            std::process::id()
        ))
    }

    /// Byte-level digest for fixture references.
    fn sha256_of(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hex::encode(hasher.finalize())
    }

    /// Fixture group declarations with tiny digests, same structure as
    /// [`component_groups`]; lets the verify paths run without 1.1 GiB
    /// payloads.
    fn fixture_groups() -> Vec<ComponentGroup> {
        let files = [
            (
                "backbone/backbone-ptq.gguf",
                FileRole::Backbone,
                b"body".as_slice(),
            ),
            ("codec/zac-keep2.gguf", FileRole::Zac, b"codec!".as_slice()),
            (
                "speaker/spk-encoder.gguf",
                FileRole::SpkEncoder,
                b"speaker".as_slice(),
            ),
            (
                "laci_heads/zonos3_mini_heads_ru.json",
                FileRole::LaciHeads,
                b"ru-head".as_slice(),
            ),
        ];
        let mut backbone = Vec::new();
        let mut shared = Vec::new();
        let mut heads = Vec::new();
        for (path, role, content) in files {
            let file = ComponentFile {
                role,
                relative_path: PathBuf::from(path),
                sha256: sha256_of(content),
                size_bytes: content.len() as u64,
            };
            match role {
                FileRole::Backbone => backbone.push(file),
                FileRole::Zac | FileRole::SpkEncoder => shared.push(file),
                FileRole::LaciHeads => heads.push(file),
            }
        }
        vec![
            ComponentGroup {
                kind: ComponentGroupKind::Backbone,
                version: BACKBONE_VERSION.to_string(),
                files: backbone,
            },
            ComponentGroup {
                kind: ComponentGroupKind::Shared,
                version: SHARED_VERSION.to_string(),
                files: shared,
            },
            ComponentGroup {
                kind: ComponentGroupKind::Heads,
                version: HEADS_VERSION.to_string(),
                files: heads,
            },
        ]
    }

    /// Write a kit with tiny placeholder bytes at the canonical location.
    fn write_fixture_kit(models_root: &Path) -> PathBuf {
        let kit_root = package_root(models_root);
        for (path, content) in [
            ("backbone/backbone-ptq.gguf", "body"),
            ("codec/zac-keep2.gguf", "codec!"),
            ("speaker/spk-encoder.gguf", "speaker"),
            ("laci_heads/zonos3_mini_heads_ru.json", "ru-head"),
        ] {
            let path = kit_root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        kit_root
    }

    #[test]
    fn mandatory_files_match_the_integrity_table_and_exclude_steer() {
        let mandatory = mandatory_files();
        assert_eq!(mandatory.len(), INTEGRITY_FILES.len());
        for ((path, role), (integrity_path, integrity_role, _, _)) in
            mandatory.iter().zip(INTEGRITY_FILES.iter())
        {
            assert_eq!(path, integrity_path);
            assert_eq!(role, integrity_role);
        }
        // The unused steering adapter is never required (contract §3).
        assert!(mandatory
            .iter()
            .all(|(path, _)| *path != OPTIONAL_STEER_RELATIVE_PATH));
        // Cloning and RU LACI requirements are marked by their own roles.
        assert!(mandatory
            .iter()
            .any(|(_, role)| *role == FileRole::SpkEncoder));
        assert!(mandatory
            .iter()
            .any(|(_, role)| *role == FileRole::LaciHeads));
        // Digests are lowercase hex of the expected length; sizes are nonzero.
        for (_, _, sha256, size) in INTEGRITY_FILES {
            assert_eq!(sha256.len(), 64);
            assert!(sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
            assert!(size > 0);
        }
    }

    #[test]
    fn component_groups_carry_versions_separately() {
        let groups = component_groups();
        let kinds: Vec<_> = groups.iter().map(|group| group.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ComponentGroupKind::Backbone,
                ComponentGroupKind::Shared,
                ComponentGroupKind::Heads
            ]
        );
        let names: Vec<_> = groups.iter().map(|group| group.kind.as_str()).collect();
        assert_eq!(names, vec!["backbone", "shared", "heads"]);
        assert_eq!(groups[0].version, BACKBONE_VERSION);
        assert_eq!(groups[1].version, SHARED_VERSION);
        assert_eq!(groups[2].version, HEADS_VERSION);
        // The backbone version is an independent constant: changing it must
        // not touch the shared groups (contract §1.2).
        assert_ne!(BACKBONE_VERSION, HEADS_VERSION);
        assert_eq!(
            groups[0]
                .files
                .iter()
                .map(|file| file.role)
                .collect::<Vec<_>>(),
            vec![FileRole::Backbone]
        );
        assert_eq!(
            groups[1]
                .files
                .iter()
                .map(|file| file.role)
                .collect::<Vec<_>>(),
            vec![FileRole::Zac, FileRole::SpkEncoder]
        );
        assert_eq!(
            groups[2]
                .files
                .iter()
                .map(|file| file.role)
                .collect::<Vec<_>>(),
            vec![FileRole::LaciHeads]
        );
        // Catalog paths keep the category prefix required by the downloader.
        for group in &groups {
            for file in &group.files {
                assert_eq!(
                    catalog_relative_path(file.relative_path.to_str().unwrap()),
                    format!(
                        "{CATEGORY_DIR}/{PACKAGE_ID}/{}",
                        file.relative_path.to_str().unwrap()
                    ),
                );
            }
        }
    }

    #[test]
    fn discover_model_is_none_for_missing_root_and_broken_for_empty_kit() {
        let temp = unique_temp_dir("missing");
        let models_root = temp.join("models");
        assert_eq!(discover_model(&models_root), None);

        std::fs::create_dir_all(package_root(&models_root)).unwrap();
        // Empty kit directory: a descriptor exists, integrity fails — missing
        // and broken must stay distinguishable (contract §2.1).
        let descriptor = discover_model(&models_root).unwrap();
        assert_eq!(descriptor.package_id, PACKAGE_ID);
        assert_eq!(descriptor.provider_id, "local-zonos3:zonos3-mini");
        assert_eq!(descriptor.provider_id, provider_id());
        assert!(!descriptor.assets_present());
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn scan_kit_reports_integrity_against_fixture_digests() {
        let temp = unique_temp_dir("scan");
        let models_root = temp.join("models");
        let kit_root = write_fixture_kit(&models_root);

        let descriptor = scan_kit(&kit_root, fixture_groups()).unwrap();
        assert!(descriptor.assets_present(), "intact kit must verify");
        assert!(descriptor.integrity_failures().is_empty());
        for kind in [
            ComponentGroupKind::Backbone,
            ComponentGroupKind::Shared,
            ComponentGroupKind::Heads,
        ] {
            assert!(descriptor.group_present(kind), "{kind:?} must be present");
        }
        assert_eq!(
            descriptor.engine_config,
            EngineLayout {
                backbone: kit_root.join("backbone/backbone-ptq.gguf"),
                zac: kit_root.join("codec/zac-keep2.gguf"),
                spk_encoder: kit_root.join("speaker/spk-encoder.gguf"),
                laci_heads_ru: kit_root.join("laci_heads/zonos3_mini_heads_ru.json"),
            }
        );
        assert_eq!(descriptor.asset_paths.len(), 4);
        assert_eq!(descriptor.root, kit_root);

        // Corrupting the ZAC decoder breaks only the shared group.
        std::fs::write(kit_root.join("codec/zac-keep2.gguf"), "tampered").unwrap();
        assert!(!descriptor.assets_present());
        assert_eq!(
            descriptor.integrity_failures(),
            vec![PathBuf::from("codec/zac-keep2.gguf")]
        );
        assert!(!descriptor.group_present(ComponentGroupKind::Shared));
        assert!(descriptor.group_present(ComponentGroupKind::Backbone));
        assert!(descriptor.group_present(ComponentGroupKind::Heads));

        // Deleting the speaker encoder keeps the failure list exact — the
        // mandatory cloning input is reported like any other broken file.
        std::fs::remove_file(kit_root.join("speaker/spk-encoder.gguf")).unwrap();
        let mut failures = descriptor.integrity_failures();
        failures.sort();
        assert_eq!(
            failures,
            vec![
                PathBuf::from("codec/zac-keep2.gguf"),
                PathBuf::from("speaker/spk-encoder.gguf")
            ]
        );
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn discover_model_enforces_audited_digests_not_fixture_content() {
        let temp = unique_temp_dir("audited");
        let models_root = temp.join("models");
        let _kit_root = write_fixture_kit(&models_root);
        // The kit root exists and every file is there, but the bytes are tiny
        // fixtures: discovery must refuse readiness against the audited
        // digests, so a copy with wrong bytes never looks installed.
        let descriptor = discover_model(&models_root).unwrap();
        assert!(!descriptor.assets_present());
        let mut failures = descriptor.integrity_failures();
        failures.sort();
        let mut expected = MANDATORY_FILES
            .map(|(path, _)| PathBuf::from(path))
            .to_vec();
        expected.sort();
        assert_eq!(failures, expected);
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn steer_is_optional_and_keeps_the_layout_documented() {
        // The mandatory set never includes steering (contract §3: не требовать
        // неиспользуемый steer).
        assert!(!MANDATORY_FILES
            .iter()
            .any(|(path, _)| path.contains("steer")));
        assert_eq!(
            catalog_relative_path(OPTIONAL_STEER_RELATIVE_PATH),
            "zonos3/zonos3-mini/steering/steer.gguf"
        );
        assert_eq!(MARKER_FILE_NAME, "zonos3.json");
        assert_eq!(LANGUAGE, "ru");
        assert_eq!(DISPLAY_NAME, "ZONOS3-Mini");
    }

    /// The main-model select constants stay anchored to the mandatory table:
    /// the stock file is the audited backbone file and lives in
    /// [`BACKBONE_DIR`].
    #[test]
    fn backbone_select_constants_match_the_mandatory_backbone_file() {
        let backbone_file = MANDATORY_FILES
            .iter()
            .find(|(_, role)| *role == FileRole::Backbone)
            .map(|(path, _)| PathBuf::from(path))
            .expect("the mandatory table declares one backbone file");
        assert_eq!(
            backbone_file.parent().and_then(Path::to_str),
            Some(BACKBONE_DIR)
        );
        assert_eq!(
            backbone_file.file_name().and_then(std::ffi::OsStr::to_str),
            Some(STOCK_BACKBONE_FILE_NAME)
        );
        assert!(STOCK_BACKBONE_FILE_NAME.ends_with(".gguf"));
    }
}
