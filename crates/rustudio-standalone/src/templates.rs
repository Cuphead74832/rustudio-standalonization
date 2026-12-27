//! The bundled-template catalog (`templates/templates.json` beside
//! the studio exe) and the missing-template error every export path
//! shares.
//!
//! Templates are prebuilt per platform by `tools/standalone/build-*.sh`
//! (or the matching CI job) and packaged beside the studio. A studio
//! package may legitimately lack some templates (e.g. the Mac/Web/
//! Android template was not built for that release): the catalog
//! lists those as `built: false` with the reason, and exporting for
//! such a platform fails with a clear message naming the build
//! script instead of a bare "file not found".

use crate::{TargetPlatform, TemplateKind};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One `templates.json` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateCatalogEntry {
    /// Lowercase platform id: `windows`/`linux`/`mac`/`web`/`android`.
    pub platform: String,
    /// `client` or `server`.
    pub kind: String,
    /// File (or, for Web, directory) name inside `templates/`.
    /// Empty when `built` is false.
    #[serde(default)]
    pub file: String,
    /// Whether this package actually ships the template. Absent in
    /// old catalogs, where every listed template was built.
    #[serde(default = "built_true")]
    pub built: bool,
    /// Why the template is absent (when `built` is false), shown in
    /// the missing-template error.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

fn built_true() -> bool {
    true
}

/// `templates/templates.json` as packaged beside the studio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateCatalog {
    pub version: u32,
    pub templates: Vec<TemplateCatalogEntry>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl TemplateCatalog {
    /// The full catalog for a package, given which templates were
    /// actually built. Every platform/kind combination the rules
    /// allow gets a row; unbuilt ones carry `reason`.
    pub fn for_package(built_files: &[&str], not_built_reason: &str) -> TemplateCatalog {
        let mut templates = Vec::new();
        for platform in TargetPlatform::ALL {
            for kind in [TemplateKind::Client, TemplateKind::Server] {
                let Some(file) = platform.template_file_name(kind) else {
                    continue;
                };
                let built = built_files.contains(&file);
                templates.push(TemplateCatalogEntry {
                    platform: platform.label().to_ascii_lowercase(),
                    kind: match kind {
                        TemplateKind::Client => "client".to_string(),
                        TemplateKind::Server => "server".to_string(),
                    },
                    file: if built {
                        file.to_string()
                    } else {
                        String::new()
                    },
                    built,
                    reason: if built {
                        String::new()
                    } else {
                        not_built_reason.to_string()
                    },
                });
            }
        }
        TemplateCatalog {
            version: 1,
            templates,
            note: "Client and Server templates are the same player binary where both \
                   exist; the exported payload profile decides menu vs headless \
                   server. Mac/Web/Android are Client-only."
                .to_string(),
        }
    }

    pub fn entry(
        &self,
        platform: TargetPlatform,
        kind: TemplateKind,
    ) -> Option<&TemplateCatalogEntry> {
        let platform = platform.label().to_ascii_lowercase();
        let kind = match kind {
            TemplateKind::Client => "client",
            TemplateKind::Server => "server",
        };
        self.templates
            .iter()
            .find(|e| e.platform == platform && e.kind == kind)
    }
}

/// The script that builds a platform's template, named in
/// missing-template errors.
pub fn template_build_script(platform: TargetPlatform) -> &'static str {
    match platform {
        TargetPlatform::Windows => "tools/standalone/build-windows.sh",
        TargetPlatform::Linux => "cargo build --release -p rustudio-player",
        TargetPlatform::Mac => "tools/standalone/build-mac.sh",
        TargetPlatform::Web => "tools/standalone/build-web.sh",
        TargetPlatform::Android => "tools/standalone/build-android.sh",
    }
}

/// Resolves the bundled template for a platform/kind inside
/// `templates_dir` (beside the studio exe), consulting
/// `templates.json` when present so an unbuilt template reports its
/// recorded reason. `Err` is the user-facing missing-template error.
pub fn bundled_template_path(
    templates_dir: &Path,
    platform: TargetPlatform,
    kind: TemplateKind,
) -> Result<PathBuf, String> {
    platform.validate_template(kind)?;
    let file = platform
        .template_file_name(kind)
        .expect("validate_template passed");
    let catalog = std::fs::read_to_string(templates_dir.join("templates.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<TemplateCatalog>(&text).ok());
    if let Some(entry) = catalog.as_ref().and_then(|c| c.entry(platform, kind)) {
        if !entry.built {
            return Err(missing_template_error(
                platform,
                kind,
                Some(&entry.reason),
            ));
        }
        if !entry.file.is_empty() {
            let path = templates_dir.join(&entry.file);
            if path.exists() {
                return Ok(path);
            }
            return Err(missing_template_error(platform, kind, None));
        }
    }
    let path = templates_dir.join(file);
    if path.exists() {
        Ok(path)
    } else {
        Err(missing_template_error(platform, kind, None))
    }
}

/// The clear error shown when a platform's template is not in the
/// package: what is missing, why (when the catalog recorded it), and
/// how to build it.
pub fn missing_template_error(
    platform: TargetPlatform,
    kind: TemplateKind,
    reason: Option<&str>,
) -> String {
    let kind = match kind {
        TemplateKind::Client => "Client",
        TemplateKind::Server => "Server",
    };
    let mut msg = format!(
        "the {} {kind} template is not included in this studio package",
        platform.label()
    );
    if let Some(reason) = reason.filter(|r| !r.trim().is_empty()) {
        msg.push_str(&format!(" ({reason})"));
    }
    msg.push_str(&format!(
        ". Build it with {} and place it in the templates/ folder beside the \
         studio, or choose a template file manually in the export profile.",
        template_build_script(platform)
    ));
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lists_unbuilt_with_reason() {
        let catalog = TemplateCatalog::for_package(
            &["windows-client.exe", "linux-client"],
            "not built for this package",
        );
        // 2 (Windows) + 2 (Linux) + 1 each Mac/Web/Android.
        assert_eq!(catalog.templates.len(), 7);
        let mac = catalog
            .entry(TargetPlatform::Mac, TemplateKind::Client)
            .unwrap();
        assert!(!mac.built && mac.file.is_empty());
        assert_eq!(mac.reason, "not built for this package");
        assert!(catalog
            .entry(TargetPlatform::Mac, TemplateKind::Server)
            .is_none());
        // Old catalogs (no built/reason fields) still parse as built.
        let old: TemplateCatalog = serde_json::from_str(
            r#"{"version":1,"templates":[{"platform":"windows","kind":"client","file":"windows-client.exe"}]}"#,
        )
        .unwrap();
        assert!(old.templates[0].built);
    }

    #[test]
    fn bundled_template_resolution_and_missing_error() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-templates-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mac-client"), b"fake mach-o").unwrap();
        let catalog = TemplateCatalog::for_package(
            &["mac-client"],
            "template not built in this package",
        );
        std::fs::write(
            dir.join("templates.json"),
            serde_json::to_string(&catalog).unwrap(),
        )
        .unwrap();
        assert_eq!(
            bundled_template_path(&dir, TargetPlatform::Mac, TemplateKind::Client).unwrap(),
            dir.join("mac-client")
        );
        let err =
            bundled_template_path(&dir, TargetPlatform::Web, TemplateKind::Client).unwrap_err();
        assert!(err.contains("Web Client template is not included"), "{err}");
        assert!(err.contains("tools/standalone/build-web.sh"), "{err}");
        assert!(err.contains("template not built"), "{err}");
        // Server on Mac is a platform-rule error, not a missing file.
        let err =
            bundled_template_path(&dir, TargetPlatform::Mac, TemplateKind::Server).unwrap_err();
        assert!(err.contains("Client-only"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
