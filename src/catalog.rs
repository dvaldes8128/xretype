use std::{
    collections::BTreeSet,
    fmt, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    automation::{
        ActionSpec, BooleanExpr, InfoDelivery, ParameterType, WorkflowDefinition,
        WorkflowOverlayOperation, WorkflowRegistry,
    },
    config::Config,
    xremap::{Layout, display_symbol, load_layouts},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CatalogKind {
    Workflow,
    Snippet,
    Layout,
    Info,
}

impl fmt::Display for CatalogKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Workflow => "workflow",
            Self::Snippet => "snippet",
            Self::Layout => "layout",
            Self::Info => "info",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    pub path: PathBuf,
    pub locator: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub label: String,
    pub kind: CatalogKind,
    pub summary: String,
    pub source: SourceLocation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParameterExplanation {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub required: bool,
    pub default: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SensitivityClass {
    None,
    Sensitive,
    Public,
    Configurable,
}

impl fmt::Display for SensitivityClass {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::None => "none",
            Self::Sensitive => "sensitive",
            Self::Public => "public",
            Self::Configurable => "configurable",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionExplanation {
    pub position: usize,
    pub action: String,
    pub shape: String,
    pub permissions: Vec<String>,
    pub sensitivity: SensitivityClass,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowExplanation {
    pub id: String,
    pub label: String,
    pub summary: String,
    pub source: SourceLocation,
    pub parameters: Vec<ParameterExplanation>,
    pub actions: Vec<ActionExplanation>,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    entries: Vec<CatalogEntry>,
    workflows: WorkflowRegistry,
    automation_file: PathBuf,
}

impl Catalog {
    pub fn load(config: &Config) -> Result<Self> {
        let automation_file = config.automation_file();
        let workflows = WorkflowRegistry::load(&automation_file)?;
        let layouts_directory = config.xremap_root().join("layouts");
        let layouts = if layouts_directory.exists() {
            load_layouts(&config.xremap_root())?
        } else {
            Vec::new()
        };
        let info_file = config.info_file();
        let information = load_information(&info_file)?;

        Self::from_sources(
            workflows,
            automation_file,
            layouts,
            info_file,
            information.as_ref(),
        )
    }

    fn from_sources(
        workflows: WorkflowRegistry,
        automation_file: PathBuf,
        layouts: Vec<Layout>,
        info_file: PathBuf,
        information: Option<&Value>,
    ) -> Result<Self> {
        let mut entries = Vec::new();
        for (name, definition) in workflows.iter() {
            entries.push(CatalogEntry {
                id: format!("workflow:{name}"),
                label: name.to_owned(),
                kind: CatalogKind::Workflow,
                summary: definition.description.clone().unwrap_or_else(|| {
                    format!("Workflow with {} action(s)", definition.actions.len())
                }),
                source: SourceLocation {
                    path: automation_file.clone(),
                    locator: format!("workflows.{name}"),
                },
            });
        }

        for (name, definition) in workflows.snippets() {
            entries.push(CatalogEntry {
                id: format!("snippet:{name}"),
                label: name.to_owned(),
                kind: CatalogKind::Snippet,
                // The body may hold sensitive text, so the catalog never
                // carries it; only the optional description is surfaced.
                summary: definition
                    .description
                    .clone()
                    .unwrap_or_else(|| "Snippet".to_owned()),
                source: SourceLocation {
                    path: automation_file.clone(),
                    locator: format!("snippets.{name}"),
                },
            });
        }

        for layout in layouts {
            for entry in layout.entries {
                entries.push(CatalogEntry {
                    id: format!("layout:{}:{}", layout.id, entry.key),
                    label: entry.label.unwrap_or_else(|| display_symbol(&entry.symbol)),
                    kind: CatalogKind::Layout,
                    summary: format!("{} · key {}", layout.name, entry.key),
                    source: SourceLocation {
                        path: layout.path.clone(),
                        locator: format!("entries.{}", entry.key),
                    },
                });
            }
        }

        if let Some(information) = information {
            let object = information
                .as_object()
                .context("personal information file must contain a JSON object")?;
            collect_information_entries(object, &info_file, &mut Vec::new(), &mut entries);
        }

        entries.sort_by(|left, right| left.id.cmp(&right.id));
        let mut ids = BTreeSet::new();
        for entry in &entries {
            if !ids.insert(&entry.id) {
                bail!("duplicate catalog ID '{}'", entry.id);
            }
        }

        Ok(Self {
            entries,
            workflows,
            automation_file,
        })
    }

    pub fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    pub fn list(&self, kind: Option<CatalogKind>) -> impl Iterator<Item = &CatalogEntry> {
        self.entries
            .iter()
            .filter(move |entry| kind.is_none_or(|kind| entry.kind == kind))
    }

    pub fn describe(&self, id: &str) -> Result<&CatalogEntry> {
        self.entries
            .iter()
            .find(|entry| entry.id == id)
            .with_context(|| format!("catalog entry '{id}' was not found"))
    }

    pub fn explain_workflow(&self, id: &str) -> Result<WorkflowExplanation> {
        let name = id
            .strip_prefix("workflow:")
            .with_context(|| format!("'{id}' is not a workflow catalog ID"))?;
        let definition = self
            .workflows
            .get(name)
            .with_context(|| format!("workflow catalog entry '{id}' was not found"))?;
        let entry = self.describe(id)?;

        Ok(WorkflowExplanation {
            id: id.to_owned(),
            label: entry.label.clone(),
            summary: entry.summary.clone(),
            source: SourceLocation {
                path: self.automation_file.clone(),
                locator: format!("workflows.{name}"),
            },
            parameters: explain_parameters(definition),
            actions: definition
                .actions
                .iter()
                .enumerate()
                .map(|(index, action)| explain_action(index + 1, action))
                .collect(),
        })
    }
}

fn load_information(path: &Path) -> Result<Option<Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(path).with_context(|| {
        format!(
            "could not read personal information file {}",
            path.display()
        )
    })?;
    let value = serde_json::from_str(&text).with_context(|| {
        format!(
            "could not parse personal information file {}",
            path.display()
        )
    })?;
    Ok(Some(value))
}

fn collect_information_entries(
    object: &serde_json::Map<String, Value>,
    source: &Path,
    path: &mut Vec<String>,
    entries: &mut Vec<CatalogEntry>,
) {
    for (name, value) in object {
        path.push(name.clone());
        if let Some(child) = value.as_object() {
            collect_information_entries(child, source, path, entries);
        } else if matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_)) {
            let canonical = canonical_info_path(path);
            entries.push(CatalogEntry {
                id: format!("info:{canonical}"),
                label: name.clone(),
                kind: CatalogKind::Info,
                summary: if path.len() == 1 {
                    "Personal information".to_owned()
                } else {
                    format!(
                        "Personal information · {}",
                        path[..path.len() - 1].join(" / ")
                    )
                },
                source: SourceLocation {
                    path: source.to_path_buf(),
                    locator: canonical,
                },
            });
        }
        path.pop();
    }
}

fn canonical_info_path(path: &[String]) -> String {
    format!(
        "/{}",
        path.iter()
            .map(|part| part.replace('~', "~0").replace('/', "~1"))
            .collect::<Vec<_>>()
            .join("/")
    )
}

fn explain_parameters(definition: &WorkflowDefinition) -> Vec<ParameterExplanation> {
    definition
        .parameters
        .iter()
        .map(|(name, parameter)| ParameterExplanation {
            name: name.clone(),
            kind: parameter_type(parameter.kind).to_owned(),
            required: parameter.default.is_none(),
            default: parameter.default.as_ref().map(|_| "<redacted>".to_owned()),
        })
        .collect()
}

fn parameter_type(kind: ParameterType) -> &'static str {
    match kind {
        ParameterType::String => "string",
        ParameterType::Integer => "integer",
        ParameterType::Boolean => "boolean",
    }
}

fn explain_action(position: usize, action: &ActionSpec) -> ActionExplanation {
    let (name, shape, permissions, sensitivity) = match action {
        ActionSpec::Type { .. } => (
            "type",
            "type(text=<redacted>)".to_owned(),
            vec!["direct-input"],
            SensitivityClass::Sensitive,
        ),
        ActionSpec::Paste { public, .. } => (
            "paste",
            "paste(text=<redacted>, public=<redacted>)".to_owned(),
            vec!["clipboard-write", "direct-input"],
            boolean_sensitivity(public),
        ),
        ActionSpec::Info {
            delivery, public, ..
        } => (
            "info",
            format!(
                "info(path=<redacted>, file=<redacted>, delivery={})",
                match delivery {
                    InfoDelivery::Paste => "paste",
                    InfoDelivery::Type => "type",
                }
            ),
            match delivery {
                InfoDelivery::Paste => {
                    vec!["personal-info-read", "clipboard-write", "direct-input"]
                }
                InfoDelivery::Type => vec!["personal-info-read", "direct-input"],
            },
            match delivery {
                InfoDelivery::Paste => boolean_sensitivity(public),
                InfoDelivery::Type => SensitivityClass::Sensitive,
            },
        ),
        ActionSpec::Key { .. } => (
            "key",
            "key(key=<redacted>)".to_owned(),
            vec!["direct-input"],
            SensitivityClass::None,
        ),
        ActionSpec::Combo { .. } => (
            "combo",
            "combo(keys=<redacted>)".to_owned(),
            vec!["direct-input"],
            SensitivityClass::None,
        ),
        ActionSpec::Sleep { .. } => (
            "sleep",
            "sleep(milliseconds=<redacted>)".to_owned(),
            vec![],
            SensitivityClass::None,
        ),
        ActionSpec::Notify { .. } => (
            "notify",
            "notify(title=<redacted>, body=<redacted>, timeout_ms=<redacted>)".to_owned(),
            vec!["desktop-notification"],
            SensitivityClass::Sensitive,
        ),
        ActionSpec::Overlay {
            operation, name, ..
        } => (
            "overlay",
            format!(
                "overlay(operation={}, name={})",
                match operation {
                    WorkflowOverlayOperation::Show => "show",
                    WorkflowOverlayOperation::Hide => "hide",
                    WorkflowOverlayOperation::Toggle => "toggle",
                },
                if name.is_some() { "<redacted>" } else { "none" }
            ),
            vec!["overlay"],
            SensitivityClass::None,
        ),
        ActionSpec::Run { .. } => (
            "run",
            "run(workflow=<redacted>, with=<redacted>)".to_owned(),
            vec!["workflow-dispatch"],
            SensitivityClass::Configurable,
        ),
    };

    ActionExplanation {
        position,
        action: name.to_owned(),
        shape,
        permissions: permissions.into_iter().map(str::to_owned).collect(),
        sensitivity,
    }
}

fn boolean_sensitivity(public: &BooleanExpr) -> SensitivityClass {
    match public {
        BooleanExpr::Literal(true) => SensitivityClass::Public,
        BooleanExpr::Literal(false) => SensitivityClass::Sensitive,
        BooleanExpr::Param(_) => SensitivityClass::Configurable,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use serde_json::json;

    use super::{Catalog, CatalogKind};
    use crate::{automation::WorkflowRegistry, xremap::Layout};

    fn fixture_path(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("xretype-catalog-{nonce}-{name}"))
    }

    #[test]
    fn builds_stable_namespaced_ids_without_personal_values() {
        let workflow_path = fixture_path("automations.yml");
        let fixture_root = fixture_path("layout-root");
        fs::create_dir(&fixture_root).unwrap();
        let layout_path = fixture_root.join("logic.yml");
        fs::write(
            &layout_path,
            "name: Logic\nselector: L\nentries:\n  - { key: a, symbol: '∧', label: and }\n",
        )
        .unwrap();
        let layouts = vec![Layout::load(&layout_path).unwrap()];
        let workflows = WorkflowRegistry::parse(
            "version: 1\nworkflows:\n  hello:\n    actions:\n      - action: paste\n        text: workflow-secret\n",
        )
        .unwrap();
        let information = json!({"Contact": {"Email": "person@example.com"}});
        let catalog = Catalog::from_sources(
            workflows,
            workflow_path,
            layouts,
            fixture_path("personal.json"),
            Some(&information),
        )
        .unwrap();

        let ids = catalog
            .entries()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            ["info:/Contact/Email", "layout:logic:a", "workflow:hello"]
        );
        let output = serde_json::to_string(catalog.entries()).unwrap();
        assert!(!output.contains("person@example.com"));
        assert!(!output.contains("workflow-secret"));

        fs::remove_dir_all(fixture_root).unwrap();
    }

    #[test]
    fn filters_and_describes_entries() {
        let catalog = Catalog::from_sources(
            WorkflowRegistry::parse(
                "version: 1\nworkflows:\n  hello:\n    actions: [{ action: sleep, milliseconds: 1 }]\n",
            )
            .unwrap(),
            "automations.yml".into(),
            Vec::new(),
            "personal.json".into(),
            None,
        )
        .unwrap();

        assert_eq!(catalog.list(Some(CatalogKind::Workflow)).count(), 1);
        assert_eq!(catalog.list(Some(CatalogKind::Info)).count(), 0);
        assert_eq!(catalog.describe("workflow:hello").unwrap().label, "hello");
        assert!(catalog.describe("workflow:missing").is_err());
    }

    #[test]
    fn workflow_explanation_redacts_literals_and_defaults() {
        let catalog = Catalog::from_sources(
            WorkflowRegistry::parse(
                "version: 1\nworkflows:\n  reveal:\n    parameters:\n      text: { type: string, default: parameter-secret }\n    actions:\n      - action: notify\n        body: notification-secret\n",
            )
            .unwrap(),
            "automations.yml".into(),
            Vec::new(),
            "personal.json".into(),
            None,
        )
        .unwrap();
        let explanation = catalog.explain_workflow("workflow:reveal").unwrap();
        let output = serde_json::to_string(&explanation).unwrap();

        assert!(output.contains("<redacted>"));
        assert!(!output.contains("parameter-secret"));
        assert!(!output.contains("notification-secret"));
    }

    #[test]
    fn snippets_appear_without_exposing_their_body() {
        let catalog = Catalog::from_sources(
            WorkflowRegistry::parse(
                "version: 2\nsnippets:\n  greeting:\n    description: A hello\n    body: \"secret-snippet-body $1\"\n",
            )
            .unwrap(),
            "automations.yml".into(),
            Vec::new(),
            "personal.json".into(),
            None,
        )
        .unwrap();

        assert_eq!(catalog.list(Some(CatalogKind::Snippet)).count(), 1);
        let entry = catalog.describe("snippet:greeting").unwrap();
        assert_eq!(entry.label, "greeting");
        assert_eq!(entry.summary, "A hello");
        let output = serde_json::to_string(catalog.entries()).unwrap();
        assert!(!output.contains("secret-snippet-body"));
    }

    #[test]
    fn canonical_info_paths_escape_json_pointer_characters() {
        let information = json!({"a/b": {"c~d": true}});
        let catalog = Catalog::from_sources(
            WorkflowRegistry::empty(),
            "automations.yml".into(),
            Vec::new(),
            "personal.json".into(),
            Some(&information),
        )
        .unwrap();

        assert_eq!(catalog.entries()[0].id, "info:/a~1b/c~0d");
    }
}
