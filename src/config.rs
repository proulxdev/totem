use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::diagnostics::{CommandOutcome, Diagnostic, EXIT_FAILURE};
use crate::dom::write_text_atomic;
use crate::error::TotemError;

pub const DEFAULT_CONFIG_PATH: &str = "totem.toml";

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub path: PathBuf,
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TotemConfig {
    /// Directory containing canonical `.rbxm` prefab models.
    pub prefab_dir: PathBuf,
    /// Root Model attribute name identifying the canonical prefab ID.
    pub attribute_name: String,
    /// Place hierarchy paths scanned for placed prefab instances.
    pub search_roots: Vec<String>,
    /// Dev-mode prefab palette folder generation settings.
    pub palette: PaletteConfig,
    /// Validation rules and banned Roblox classes.
    pub validation: ValidationConfig,
    #[serde(skip)]
    pub base_dir: PathBuf,
}

impl Default for TotemConfig {
    fn default() -> Self {
        Self {
            prefab_dir: PathBuf::from("assets/prefabs"),
            attribute_name: "PrefabId".to_string(),
            search_roots: vec!["Workspace/Maps".to_string()],
            palette: PaletteConfig::default(),
            validation: ValidationConfig::default(),
            base_dir: PathBuf::from("."),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PaletteConfig {
    /// Whether dev hydration populates a palette folder with all canonical prefabs.
    pub enabled: bool,
    /// Destination path in the place DataModel for the palette folder.
    pub target_path: String,
}

impl Default for PaletteConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            target_path: "ServerStorage/_TotemPalette".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ValidationConfig {
    /// Instance ClassNames rejected by `validate` and `hydrate`.
    pub banned_classes: Vec<String>,
    /// Whether `SurfaceAppearance` is permitted on hydrated/canonical models.
    pub allow_surface_appearance: bool,
}

impl Default for ValidationConfig {
    fn default() -> Self {
        Self {
            banned_classes: vec![
                "Terrain".to_string(),
                "PartOperation".to_string(),
                "UnionOperation".to_string(),
                "NegateOperation".to_string(),
                "EditableImage".to_string(),
                "EditableMesh".to_string(),
                "BaseWrap".to_string(),
                "PackageLink".to_string(),
                "Script".to_string(),
                "LocalScript".to_string(),
                "ModuleScript".to_string(),
            ],
            allow_surface_appearance: true,
        }
    }
}

impl TotemConfig {
    /// Load configuration from `explicit_path` if provided, or `totem.toml` if it exists;
    /// falls back to default configuration when using the implicit default path and no file exists.
    pub fn load(explicit_path: Option<&Path>) -> Result<Self, TotemError> {
        let (path, required) = match explicit_path {
            Some(p) => (p, true),
            None => (Path::new(DEFAULT_CONFIG_PATH), false),
        };

        if !path.exists() {
            if required {
                return Err(TotemError::ConfigNotFound(path.to_path_buf()));
            }
            let cfg = Self::default();
            cfg.validate_ranges()?;
            return Ok(cfg);
        }

        let raw = fs::read_to_string(path).map_err(|source| TotemError::ConfigIo {
            path: path.to_path_buf(),
            source,
        })?;
        let mut config: Self = toml::from_str(&raw).map_err(|source| TotemError::ConfigParse {
            path: path.to_path_buf(),
            source,
        })?;
        config.base_dir = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        config.validate_ranges()?;
        Ok(config)
    }

    /// Validate configured values.
    pub fn validate_ranges(&self) -> Result<(), TotemError> {
        if self.attribute_name.trim().is_empty() {
            return Err(TotemError::ConfigValidation(
                "attribute_name cannot be empty".to_string(),
            ));
        }
        if self.palette.enabled && self.palette.target_path.trim().is_empty() {
            return Err(TotemError::ConfigValidation(
                "palette.target_path cannot be empty when palette.enabled = true".to_string(),
            ));
        }
        Ok(())
    }

    pub fn resolved_prefab_dir(&self) -> PathBuf {
        if self.prefab_dir.is_absolute() {
            self.prefab_dir.clone()
        } else {
            self.base_dir.join(&self.prefab_dir)
        }
    }

    pub fn effective_banned_classes(&self) -> BTreeSet<String> {
        let mut banned: BTreeSet<String> = self.validation.banned_classes.iter().cloned().collect();
        if !self.validation.allow_surface_appearance {
            banned.insert("SurfaceAppearance".to_string());
        }
        banned
    }

    /// Render a commented default `totem.toml` configuration template.
    pub fn default_template() -> String {
        r#"# Totem prefab build & syncback configuration

prefab_dir = "assets/prefabs"
attribute_name = "PrefabId"
search_roots = ["Workspace/Maps"]

[palette]
enabled = true
target_path = "ServerStorage/_TotemPalette"

[validation]
# Scripts belong in Rojo-managed .luau files (driven via CollectionService tags
# and root Attributes). Remove these from `banned_classes` if you intentionally
# embed scripts inside prefabs or maps.
banned_classes = [
  "Terrain",
  "PartOperation",
  "UnionOperation",
  "NegateOperation",
  "EditableImage",
  "EditableMesh",
  "BaseWrap",
  "PackageLink",
  "Script",
  "LocalScript",
  "ModuleScript",
]
allow_surface_appearance = true
"#
        .to_string()
    }
}

/// Scaffold a commented default `totem.toml` file atomically.
pub fn init(opts: &InitOptions) -> CommandOutcome {
    if opts.path.exists() && !opts.force {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "init",
            json!({ "path": opts.path.display().to_string() }),
            vec![Diagnostic::error(
                "CONFIG_EXISTS",
                opts.path.display().to_string(),
                format!(
                    "{} already exists; re-run with --force to overwrite",
                    opts.path.display()
                ),
            )],
        );
    }

    let template = TotemConfig::default_template();
    if let Err(err) = write_text_atomic(&opts.path, &template, false) {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "init",
            json!({}),
            vec![Diagnostic::error(
                "INIT_WRITE_ERROR",
                opts.path.display().to_string(),
                err.to_string(),
            )],
        );
    }

    CommandOutcome::success(
        "init",
        json!({
            "path": opts.path.display().to_string(),
            "forced": opts.force,
        }),
        Vec::new(),
    )
}
