// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Dependency layering rules (docs/architecture.md, Layers).
//!
//! The rule engine works on a small, metadata-independent model so it can be
//! unit-tested; `from_metadata` builds that model from `cargo metadata`.

use serde_json::Value;

/// Where a workspace crate sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Regular layered crate.
    Layer(u8),
    /// Layer 0, and additionally may depend on no workspace crate at all.
    Standalone,
    /// Test tooling: may depend on anything up to L5 (it sits at L6 for rule
    /// purposes); other crates may use it only as a dev-dependency.
    Testkit,
    /// Binaries and build tooling: exempt from the rules.
    Exempt,
}

impl Class {
    fn layer(self) -> Option<u8> {
        match self {
            Class::Layer(l) => Some(l),
            Class::Standalone => Some(0),
            Class::Testkit => Some(6),
            Class::Exempt => None,
        }
    }
}

/// The layering table. Names are package names without the `lantern-word-`
/// prefix.
pub const TABLE: &[(&str, Class)] = &[
    ("geom", Class::Layer(0)),
    ("control-key", Class::Standalone),
    ("validate", Class::Standalone),
    ("doc", Class::Layer(1)),
    ("fonts", Class::Layer(1)),
    ("layout", Class::Layer(2)),
    ("docx", Class::Layer(2)),
    ("docbin", Class::Layer(2)),
    ("formats", Class::Layer(2)),
    ("render", Class::Layer(3)),
    ("pdf", Class::Layer(3)),
    ("engine", Class::Layer(4)),
    ("mcp", Class::Layer(5)),
    ("zotero", Class::Layer(5)),
    ("ui-egui", Class::Layer(6)),
    ("testkit", Class::Testkit),
    // apps and tooling
    ("lantern-word", Class::Exempt),
    ("cli", Class::Exempt),
    ("web", Class::Exempt),
    ("xtask", Class::Exempt),
];

/// Explicit orderings *within* a layer (earlier may be used by later):
/// in L1 `fonts` may use `doc`, and in L2 `formats` uses `docx`.
pub const INTRA_LAYER_ORDER: &[&[&str]] = &[&["doc", "fonts"], &["docx", "formats"]];

fn intra_layer_allowed(from: &str, to: &str) -> bool {
    let (from, to) = (short_name(from), short_name(to));
    INTRA_LAYER_ORDER.iter().any(|chain| match (chain.iter().position(|n| *n == from), chain.iter().position(|n| *n == to)) {
        (Some(f), Some(t)) => t < f,
        _ => false,
    })
}

/// External crates that constitute a UI toolkit / windowing dependency.
/// Entries ending in `*` are prefixes.
/// `lantern-ui` depends on `egui`, `lantern-ui-test-kit` wraps `egui_kittest`, and
/// `lantern-window` and `lantern-update` carry `egui` features enabled in this workspace;
/// those crates also arrive through the `lantern` umbrella crate's features ([`LANTERN_UI_FEATURES`]),
/// so neither the crate names nor those facade features may be depended on below L6.
pub const UI_CRATES: &[&str] =
    &["egui", "eframe", "winit", "egui_kittest", "rfd", "bevy*", "lantern-ui", "lantern-ui-test-kit", "lantern-window", "lantern-update"];

/// Features on the `lantern` umbrella crate that pull in `egui` or UI/windowing crates, including
/// facade aliases that transitively enable one of them (e.g. `ui-app` enables `ui`).
/// Derived from the `[features]` table of `lantern` at the pinned lantern-libs rev.
pub const LANTERN_UI_FEATURES: &[&str] = &[
    "ui",
    "ui-testing",
    "ui-app",
    "ui-cloud",
    "ui-color_fonts",
    "ui-esign",
    "ui-share",
    "ui-snapshot",
    "ui-system_fonts",
    "screen-testing",
    "suite",
    "window",
    "window-appkit",
    "update",
    "update-local-mirror",
    "update-oci_migration",
    "cloud-ui",
    "cloud-ui-cloud",
    "cloud-ui-esign",
    "cloud-ui-share",
    "color-ui",
    "color-ui-drawingml",
    "draw",
    "imaging",
    "keymap-egui",
];

/// First layer allowed to use UI crates.
pub const UI_MIN_LAYER: u8 = 6;

pub fn short_name(pkg: &str) -> &str {
    pkg.strip_prefix("lantern-word-").unwrap_or(pkg)
}

pub fn classify(pkg: &str) -> Option<Class> {
    let s = short_name(pkg);
    TABLE.iter().find(|(n, _)| *n == s).map(|(_, c)| *c)
}

fn is_ui_crate(name: &str) -> bool {
    UI_CRATES.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == *p,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepKind {
    Normal,
    Dev,
    Build,
}

#[derive(Debug, Clone)]
pub struct Dep {
    pub name: String,
    pub kind: DepKind,
    /// `true` if the dependency is a workspace member.
    pub workspace: bool,
    /// Features enabled on this dependency edge.
    pub features: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Crate {
    pub name: String,
    pub deps: Vec<Dep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    Unregistered { krate: String },
    Upward { krate: String, dep: String, from: u8, to: u8, kind: DepKind },
    StandaloneHasWorkspaceDep { krate: String, dep: String },
    TestkitAsNormalDep { krate: String },
    UiBelowL6 { krate: String, dep: String, layer: u8 },
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Violation::Unregistered { krate } => {
                write!(f, "{krate}: unknown workspace crate; register it in xtask/src/layers.rs TABLE (see docs/architecture.md, Layers)")
            }
            Violation::Upward { krate, dep, from, to, kind } => {
                write!(f, "{krate} (L{from}) -> {dep} (L{to}) [{kind:?}]: may only depend on strictly lower layers")
            }
            Violation::StandaloneHasWorkspaceDep { krate, dep } => {
                write!(f, "{krate}: standalone crate must not depend on workspace crate {dep}")
            }
            Violation::TestkitAsNormalDep { krate } => {
                write!(f, "{krate}: lantern-word-testkit may only be a dev-dependency")
            }
            Violation::UiBelowL6 { krate, dep, layer } => {
                write!(f, "{krate} (L{layer}) depends on UI crate `{dep}`; UI toolkits are only allowed in L6+")
            }
        }
    }
}

/// Check all rules. Returns violations sorted for stable output.
pub fn check(crates: &[Crate]) -> Vec<Violation> {
    let mut out = Vec::new();
    for c in crates {
        let Some(class) = classify(&c.name) else {
            out.push(Violation::Unregistered { krate: c.name.clone() });
            continue;
        };
        if class == Class::Exempt {
            continue;
        }
        let layer = class.layer().unwrap_or(0);
        for d in &c.deps {
            // Self dev-dependencies (e.g. to enable features in tests) are fine.
            if d.name == c.name {
                continue;
            }
            if layer < UI_MIN_LAYER {
                if is_ui_crate(&d.name) {
                    out.push(Violation::UiBelowL6 { krate: c.name.clone(), dep: d.name.clone(), layer });
                }
                if d.name == "lantern" {
                    for feat in d.features.iter().filter(|f| LANTERN_UI_FEATURES.contains(&f.as_str())) {
                        out.push(Violation::UiBelowL6 { krate: c.name.clone(), dep: format!("lantern[{feat}]"), layer });
                    }
                }
            }
            if d.workspace {
                if class == Class::Standalone {
                    out.push(Violation::StandaloneHasWorkspaceDep { krate: c.name.clone(), dep: d.name.clone() });
                    continue;
                }
                match classify(&d.name) {
                    Some(Class::Testkit) if d.kind != DepKind::Dev => {
                        out.push(Violation::TestkitAsNormalDep { krate: c.name.clone() });
                    }
                    // Unregistered deps are reported on their own entry; testkit dev deps are allowed.
                    None | Some(Class::Testkit) => {}
                    Some(dc) => {
                        let to = dc.layer().unwrap_or(u8::MAX);
                        if to >= layer && !(to == layer && intra_layer_allowed(&c.name, &d.name)) {
                            out.push(Violation::Upward {
                                krate: c.name.clone(),
                                dep: d.name.clone(),
                                from: layer,
                                to: if to == u8::MAX { 7 } else { to },
                                kind: d.kind,
                            });
                        }
                    }
                }
            }
        }
    }
    out.sort_by_key(ToString::to_string);
    out.dedup();
    out
}

/// Extract `dep/feature` and `dep?/feature` activations from a package's `[features]` map (#9648).
fn feature_table_dep_features(pkg: &Value) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    for entries in pkg["features"].as_object().into_iter().flat_map(|m| m.values()) {
        for item in entries.as_array().into_iter().flatten().filter_map(Value::as_str) {
            if let Some((raw_dep, feat)) = item.split_once('/') {
                let dep = raw_dep.strip_suffix('?').unwrap_or(raw_dep);
                if !dep.is_empty() && !feat.is_empty() {
                    out.push((dep, feat));
                }
            }
        }
    }
    out
}

/// Build the model from `cargo metadata --format-version 1 --no-deps`.
pub fn from_metadata(meta: &Value) -> Result<Vec<Crate>, String> {
    let pkgs = meta["packages"].as_array().ok_or("metadata: no packages array")?;
    let members: Vec<&str> = pkgs.iter().filter_map(|p| p["name"].as_str()).collect();
    let mut out = Vec::new();
    for p in pkgs {
        let name = p["name"].as_str().ok_or("package without name")?.to_owned();
        let table_features = feature_table_dep_features(p);
        let mut deps = Vec::new();
        for d in p["dependencies"].as_array().into_iter().flatten() {
            let dname = d["name"].as_str().unwrap_or_default().to_owned();
            let dep_key = d["rename"].as_str().unwrap_or(&dname);
            let kind = match d["kind"].as_str() {
                Some("dev") => DepKind::Dev,
                Some("build") => DepKind::Build,
                _ => DepKind::Normal,
            };
            let workspace = members.contains(&dname.as_str()) || d["path"].is_string();
            let mut features: Vec<String> = d["features"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
            for &(target, feat) in &table_features {
                if target == dep_key && !features.iter().any(|existing| existing == feat) {
                    features.push(feat.to_owned());
                }
            }
            deps.push(Dep { name: dname, kind, workspace, features });
        }
        out.push(Crate { name, deps });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub fn describe(class: Option<Class>) -> String {
    match class {
        Some(Class::Layer(l)) => format!("L{l}"),
        Some(Class::Standalone) => "L0 standalone".into(),
        Some(Class::Testkit) => "testkit".into(),
        Some(Class::Exempt) => "exempt".into(),
        None => "UNREGISTERED".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, deps: &[(&str, DepKind, bool)]) -> Crate {
        Crate {
            name: name.into(),
            deps: deps.iter().map(|(n, k, w)| Dep { name: (*n).into(), kind: *k, workspace: *w, features: Vec::new() }).collect(),
        }
    }

    fn c_feat(name: &str, dep: &str, features: &[&str]) -> Crate {
        Crate {
            name: name.into(),
            deps: vec![Dep { name: dep.into(), kind: Normal, workspace: false, features: features.iter().map(|f| (*f).into()).collect() }],
        }
    }
    use DepKind::*;

    #[test]
    fn clean_downward_graph_passes() {
        let g = [
            c("lantern-word-geom", &[("kurbo", Normal, false)]),
            c("lantern-word-doc", &[("lantern-word-geom", Normal, true)]),
            c("lantern-word-engine", &[("lantern-word-doc", Normal, true), ("lantern-word-testkit", Dev, true)]),
            c("lantern-word-ui-egui", &[("lantern-word-engine", Normal, true), ("egui", Normal, false)]),
            c("lantern-word-cli", &[("lantern-word-ui-egui", Normal, true)]),
        ];
        assert!(check(&g).is_empty(), "{:?}", check(&g));
    }

    #[test]
    fn upward_dependency_flagged() {
        let v = check(&[c("lantern-word-doc", &[("lantern-word-engine", Normal, true)])]);
        assert!(matches!(v[..], [Violation::Upward { from: 1, to: 4, .. }]));
    }

    #[test]
    fn sideways_dependency_flagged() {
        let v = check(&[c("lantern-word-layout", &[("lantern-word-docx", Normal, true)])]);
        assert!(matches!(v[..], [Violation::Upward { from: 2, to: 2, .. }]));
    }

    #[test]
    fn l0_foundation_chain_allowed_one_way() {
        assert!(check(&[c("lantern-word-doc", &[("lantern-word-geom", Normal, true)])]).is_empty());
        let v = check(&[c("lantern-word-geom", &[("lantern-word-doc", Normal, true)])]);
        assert!(matches!(v[..], [Violation::Upward { from: 0, to: 1, .. }]));
    }

    #[test]
    fn self_dev_dependency_ignored() {
        assert!(check(&[c("lantern-word-doc", &[("lantern-word-doc", Dev, true)])]).is_empty());
    }

    #[test]
    fn upward_dev_dependency_flagged() {
        let v = check(&[c("lantern-word-geom", &[("lantern-word-doc", Dev, true)])]);
        assert!(matches!(v[..], [Violation::Upward { kind: Dev, .. }]));
    }

    #[test]
    fn ui_crates_below_l6_flagged() {
        for dep in
            ["egui", "eframe", "winit", "egui_kittest", "rfd", "bevy_ecs", "bevy", "lantern-ui", "lantern-ui-test-kit", "lantern-window", "lantern-update"]
        {
            for workspace in [false, true] {
                let v = check(&[c("lantern-word-engine", &[(dep, Normal, workspace)])]);
                assert!(matches!(v[..], [Violation::UiBelowL6 { layer: 4, .. }]), "{dep} (workspace={workspace})");
            }
        }
        assert!(check(&[c("lantern-word-engine", &[("egui_extras_not", Normal, false)])]).is_empty());
        assert!(!check(&[c("lantern-word-mcp", &[("winit", Normal, false)])]).is_empty());
    }

    #[test]
    fn lantern_ui_features_below_l6_flagged() {
        for feat in LANTERN_UI_FEATURES {
            let v = check(&[c_feat("lantern-word-mcp", "lantern", &["automation", feat])]);
            assert!(
                matches!(&v[..], [Violation::UiBelowL6 { layer: 5, dep, .. }] if dep == &format!("lantern[{feat}]")),
                "expected UiBelowL6 for lantern[{feat}], got {v:?}"
            );
        }
        let v = check(&[c_feat("lantern-word-mcp", "lantern", &["ui-app"])]);
        assert!(matches!(&v[..], [Violation::UiBelowL6 { dep, .. }] if dep == "lantern[ui-app]"), "{v:?}");
        assert!(check(&[c_feat("lantern-word-mcp", "lantern", &["automation", "control", "settings"])]).is_empty());
        assert!(check(&[c_feat("lantern-word-ui-egui", "lantern", &["ui", "window"])]).is_empty());
    }

    #[test]
    fn unregistered_crate_is_error() {
        let v = check(&[c("lantern-word-mystery", &[])]);
        assert!(matches!(&v[..], [Violation::Unregistered { krate }] if krate == "lantern-word-mystery"));
        let msg = v[0].to_string();
        assert!(msg.contains("register") && msg.contains("docs/architecture.md"), "{msg}");
    }

    #[test]
    fn testkit_only_as_dev_dependency() {
        let v = check(&[c("lantern-word-render", &[("lantern-word-testkit", Normal, true)])]);
        assert!(matches!(v[..], [Violation::TestkitAsNormalDep { .. }]));
        assert!(check(&[c("lantern-word-render", &[("lantern-word-testkit", Dev, true)])]).is_empty());
        // testkit itself may use anything up to L5 but not L6 crates.
        assert!(check(&[c("lantern-word-testkit", &[("lantern-word-engine", Normal, true)])]).is_empty());
        assert!(!check(&[c("lantern-word-testkit", &[("lantern-word-ui-egui", Normal, true)])]).is_empty());
    }

    #[test]
    fn apps_and_xtask_exempt() {
        for app in ["lantern-word", "lantern-word-cli", "lantern-word-web", "xtask"] {
            assert!(check(&[c(app, &[("egui", Normal, false), ("lantern-word-ui-egui", Normal, true)])]).is_empty());
        }
    }

    #[test]
    fn metadata_parsing() {
        let meta: Value = serde_json::from_str(
            r#"{"packages":[
                {"name":"lantern-word-doc","dependencies":[
                    {"name":"lantern-word-geom","kind":null,"path":"/x/crates/geom"},
                    {"name":"serde","kind":null,"features":["derive"]},
                    {"name":"proptest","kind":"dev"}]},
                {"name":"lantern-word-geom","dependencies":[]}
            ]}"#,
        )
        .unwrap();
        let g = from_metadata(&meta).unwrap();
        assert_eq!(g.len(), 2);
        let doc = g.iter().find(|c| c.name == "lantern-word-doc").unwrap();
        assert!(doc.deps[0].workspace && !doc.deps[1].workspace);
        assert_eq!(doc.deps[1].features, vec!["derive"]);
        assert_eq!(doc.deps[2].kind, Dev);
        assert!(check(&g).is_empty());
    }

    #[test]
    fn lantern_ui_features_from_package_features_table_flagged() {
        let meta: Value = serde_json::from_str(
            r#"{"packages":[
                {
                    "name": "lantern-word-mcp",
                    "dependencies": [
                        {"name": "lantern", "kind": null, "features": ["automation"]},
                        {"name": "lantern", "rename": "lantern_opt", "kind": null, "optional": true, "features": []}
                    ],
                    "features": {
                        "gui": ["lantern/ui"],
                        "weak": ["lantern?/window"],
                        "renamed": ["lantern_opt/ui-app"],
                        "safe": ["lantern/control"]
                    }
                },
                {
                    "name": "lantern-word-engine",
                    "dependencies": [
                        {"name": "lantern", "kind": null, "features": []}
                    ],
                    "features": {
                        "safe": ["lantern/automation", "lantern?/settings"]
                    }
                },
                {
                    "name": "lantern-word-ui-egui",
                    "dependencies": [
                        {"name": "lantern", "kind": null, "features": []}
                    ],
                    "features": {
                        "test-ui": ["lantern/ui-testing", "lantern?/ui"]
                    }
                }
            ]}"#,
        )
        .unwrap();
        let g = from_metadata(&meta).unwrap();
        let v = check(&g);
        let deps: Vec<(&str, &str)> = v
            .iter()
            .filter_map(|item| match item {
                Violation::UiBelowL6 { krate, dep, layer: 5 } => Some((krate.as_str(), dep.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            deps,
            vec![("lantern-word-mcp", "lantern[ui-app]"), ("lantern-word-mcp", "lantern[ui]"), ("lantern-word-mcp", "lantern[window]")],
            "unexpected violations: {v:?}"
        );
        assert_eq!(v.len(), 3, "non-UI features and L6 crates must not be flagged: {v:?}");
    }
}
