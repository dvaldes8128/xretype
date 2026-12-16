use std::{
    collections::{BTreeMap, VecDeque},
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::{
    config::Config,
    xremap::layout::{Layout, load_layouts, slug},
};

const OLD_LAYOUTS_BEGIN: &str =
    "# BEGIN GENERATED LAYOUTS (run: scripts/generate_xremap_layouts.py)";
const LAYOUTS_BEGIN: &str =
    "# BEGIN GENERATED LAYOUTS (run: xretype xremap generate --only layouts)";
const LAYOUTS_END: &str = "# END GENERATED LAYOUTS";
const OLD_INFO_BEGIN: &str =
    "# BEGIN GENERATED PERSONAL_INFO (run: scripts/generate_xremap_personal_info.py)";
const INFO_BEGIN: &str =
    "# BEGIN GENERATED PERSONAL_INFO (run: xretype xremap generate --only personal-info)";
const INFO_END: &str = "# END GENERATED PERSONAL_INFO";
const SESSION_BEGIN: &str =
    "# BEGIN GENERATED SESSION (run: xretype xremap generate --only session)";
const SESSION_END: &str = "# END GENERATED SESSION";

/// The key that opens an interactive session and enters the session mode.
const SESSION_TRIGGER: &str = "F21";
/// The xremap mode in which keys are forwarded to the daemon's session.
const SESSION_MODE: &str = "xretype_session";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerateSection {
    Layouts,
    PersonalInfo,
    Session,
}

#[derive(Debug, Clone, Default)]
pub struct GenerateOptions {
    pub root: Option<PathBuf>,
    pub section: Option<GenerateSection>,
    pub dry_run: bool,
    pub check: bool,
}

pub fn generate(config: &Config, options: &GenerateOptions) -> Result<bool> {
    let root = options.root.clone().unwrap_or_else(|| config.xremap_root());
    let config_path = root.join("config.yml");
    let original = fs::read_to_string(&config_path)
        .with_context(|| format!("could not read {}", config_path.display()))?;
    let executable = resolve_executable(config)?;
    let mut updated = original.clone();

    if options.section.is_none() || options.section == Some(GenerateSection::PersonalInfo) {
        updated = generate_personal_info(config, &root, &executable, &updated)?;
    }
    if options.section.is_none() || options.section == Some(GenerateSection::Layouts) {
        updated = generate_layouts(&root, &executable, &updated)?;
    }

    // The experimental session block is opt-in: it is generated only where
    // config.yml carries its markers, unless it is requested explicitly.
    if options.section == Some(GenerateSection::Session)
        || (options.section.is_none() && has_marker(&updated, SESSION_BEGIN))
    {
        updated = generate_session(&executable, &updated)?;
    }

    let changed = updated != original;
    if options.dry_run {
        print!("{updated}");
    } else if options.check {
        if changed {
            bail!("generated xremap configuration is out of date");
        }
    } else if changed {
        let backup = root.join("config.yml.bak");
        atomic_write(&backup, original.as_bytes())?;
        atomic_write(&config_path, updated.as_bytes())?;
    }
    Ok(changed)
}

fn has_marker(text: &str, marker: &str) -> bool {
    text.lines().any(|line| line.trim() == marker)
}

/// The lightweight key client installed next to `xretype`. xremap starts one
/// process per key event, so a mapping must not launch the full CLI, whose
/// graphical libraries make every start tens of milliseconds slower.
fn key_client(executable: &Path) -> PathBuf {
    executable.with_file_name("xretype-key")
}

fn generate_session(executable: &Path, config_text: &str) -> Result<String> {
    let client = key_client(executable);
    if !client.is_file() {
        eprintln!(
            "warning: {} does not exist; the generated session mappings need it. Install all \
             binaries (`just install-binaries`) or set [xremap] executable to an xretype \
             installed beside xretype-key.",
            client.display()
        );
    }
    let block = render_session(executable);
    replace_generated_block(
        config_text,
        &[SESSION_BEGIN],
        SESSION_END,
        SESSION_BEGIN,
        block.trim_end(),
    )
}

/// Printable keys of a US keyboard as `(xremap key, plain, shifted)`. xremap
/// names physical keys, so this assumes a US layout; other layouts need their
/// own table.
fn session_printable_keys() -> Vec<(String, String, String)> {
    let mut keys = Vec::new();
    for letter in 'a'..='z' {
        keys.push((
            letter.to_string(),
            letter.to_string(),
            letter.to_ascii_uppercase().to_string(),
        ));
    }
    for (digit, shifted) in "1234567890".chars().zip("!@#$%^&*()".chars()) {
        keys.push((digit.to_string(), digit.to_string(), shifted.to_string()));
    }
    for (name, plain, shifted) in [
        ("GRAVE", "`", "~"),
        ("MINUS", "-", "_"),
        ("EQUAL", "=", "+"),
        ("LEFTBRACE", "[", "{"),
        ("RIGHTBRACE", "]", "}"),
        ("BACKSLASH", "\\", "|"),
        ("SEMICOLON", ";", ":"),
        ("APOSTROPHE", "'", "\""),
        ("COMMA", ",", "<"),
        ("DOT", ".", ">"),
        ("SLASH", "/", "?"),
    ] {
        keys.push((name.to_owned(), plain.to_owned(), shifted.to_owned()));
    }
    keys
}

/// The session mode: every printable key, navigation, commit, and cancel
/// forwarded to the daemon's single interactive session by a launch mapping.
/// Escape and commit switch xremap back to the default mode before launching,
/// so the keyboard returns to normal even when xretyped is down.
fn render_session(executable: &Path) -> String {
    let client = key_client(executable);
    let send = |key: &str| {
        format!(
            "        - launch: {}",
            json_argv(&[path_string(&client), key.to_owned()])
        )
    };
    let mut lines = vec![
        "  - name: XReType Session Trigger".to_owned(),
        "    remap:".to_owned(),
        format!("      {SESSION_TRIGGER}:"),
        format!("        - set_mode: {SESSION_MODE}"),
        format!(
            "        - launch: {}",
            json_argv(&[
                path_string(executable),
                "session".to_owned(),
                "open".to_owned(),
                "--kind".to_owned(),
                "palette".to_owned(),
            ])
        ),
        String::new(),
        "  - name: XReType Session".to_owned(),
        format!("    mode: {SESSION_MODE}"),
        "    exact_match: true".to_owned(),
        "    remap:".to_owned(),
    ];
    for (key, action, leaves_mode) in [
        ("Esc", "cancel", true),
        ("Ctrl-Enter", "commit", true),
        ("Tab", "tab", false),
        ("Shift-Tab", "shift-tab", false),
        ("Backspace", "backspace", false),
        ("Enter", "enter", false),
        ("Space", "space", false),
        ("Shift-Space", "space", false),
    ] {
        lines.push(format!("      {}:", yaml_key(key)));
        if leaves_mode {
            lines.push("        - set_mode: default".to_owned());
        }
        lines.push(send(action));
    }
    for (key, plain, shifted) in session_printable_keys() {
        lines.push(format!("      {}:", yaml_key(&key)));
        lines.push(send(&plain));
        lines.push(format!("      {}:", yaml_key(&shifted_key(&key))));
        lines.push(send(&shifted));
    }
    lines.join("\n")
}

fn generate_layouts(root: &Path, executable: &Path, config_text: &str) -> Result<String> {
    let layouts = load_layouts(root)?;
    let template_path = root.join("templates/xremap_layouts_block.tmpl");
    let template = fs::read_to_string(&template_path)
        .with_context(|| format!("could not read {}", template_path.display()))?;
    let block = template
        .replace(
            "${trigger_block}",
            &render_layout_trigger(&layouts, executable),
        )
        .replace("${menu_block}", &render_layout_menu(&layouts, executable))
        .replace(
            "${layers_block}",
            &render_layout_layers(&layouts, executable),
        );
    replace_generated_block(
        config_text,
        &[OLD_LAYOUTS_BEGIN, LAYOUTS_BEGIN],
        LAYOUTS_END,
        LAYOUTS_BEGIN,
        block.trim_end(),
    )
}

fn render_layout_trigger(layouts: &[Layout], executable: &Path) -> String {
    let listing = format!(
        " {}",
        layouts
            .iter()
            .map(|layout| format!("{} - {}", layout.selector, layout.name))
            .collect::<Vec<_>>()
            .join(" \\n ")
    );
    [
        "  - name: Layouts Trigger".to_owned(),
        "    remap:".to_owned(),
        "      F22:".to_owned(),
        "        remap:".to_owned(),
        "          # Double-tap trigger enters the shared Layouts menu.".to_owned(),
        "          F22:".to_owned(),
        "            - set_mode: layouts".to_owned(),
        format!(
            "            - launch: {}",
            notify_argv(executable, "Layouts", &listing, 5000)
        ),
        "        timeout_millis: 200".to_owned(),
        "        timeout_key: F22".to_owned(),
    ]
    .join("\n")
}

fn render_layout_menu(layouts: &[Layout], executable: &Path) -> String {
    let mut lines = vec![
        "  - name: Layouts Menu".to_owned(),
        "    mode: layouts".to_owned(),
        "    remap:".to_owned(),
        "      Esc:".to_owned(),
        "        - set_mode: default".to_owned(),
    ];
    for layout in layouts {
        lines.extend([
            format!("      {}:", yaml_key(&layout.selector)),
            format!("        - set_mode: {}", layout.mode),
            format!(
                "        - launch: {}",
                json_argv(&[
                    path_string(executable),
                    "overlay".to_owned(),
                    "show".to_owned(),
                    layout.id.clone(),
                ])
            ),
        ]);
    }
    lines.join("\n")
}

fn render_layout_layers(layouts: &[Layout], executable: &Path) -> String {
    let mut blocks = Vec::new();
    for layout in layouts {
        let base_entries = layout
            .entries
            .iter()
            .filter(|entry| layout.prefix_target(&entry.key).is_none())
            .collect::<Vec<_>>();
        let prefix_entries = layout
            .entries
            .iter()
            .filter_map(|entry| layout.prefix_target(&entry.key).map(|key| (key, entry)))
            .collect::<Vec<_>>();
        blocks.extend([
            String::new(),
            format!("  - name: Layout - {}", layout.name),
            format!("    mode: {}", layout.mode),
            "    exact_match: true".to_owned(),
            "    remap:".to_owned(),
            "      Esc:".to_owned(),
            "        - set_mode: default".to_owned(),
            format!(
                "        - launch: {}",
                json_argv(&[
                    path_string(executable),
                    "overlay".to_owned(),
                    "hide".to_owned(),
                ])
            ),
        ]);
        if !prefix_entries.is_empty() {
            blocks.extend([
                format!("      {}:", yaml_key(&layout.prefix)),
                format!("        - set_mode: {}", prefix_mode(layout)),
                format!(
                    "        - launch: {}",
                    overlay_show_argv(executable, &layout.id, "prefix")
                ),
            ]);
            for (key, entry) in &prefix_entries {
                let shifted_key = shifted_key(key);
                if base_entries.iter().any(|entry| entry.key == shifted_key) {
                    continue;
                }
                let symbol = entry.symbol.replace("\\n", "\n");
                blocks.extend([
                    format!("      {}:", yaml_key(&shifted_key)),
                    format!(
                        "        - launch: {}",
                        json_argv(&[path_string(executable), "paste".to_owned(), symbol,])
                    ),
                ]);
            }
        }
        for entry in &base_entries {
            let symbol = entry.symbol.replace("\\n", "\n");
            let transparent_key = left_alt_passthrough_key(&entry.key);
            let transparent_value = left_alt_passthrough_value(&transparent_key);
            blocks.extend([
                format!("      {}:", yaml_key(&transparent_key)),
                format!("        - {}", yaml_key(&transparent_value)),
            ]);
            let shifted_key = shifted_key(&entry.key);
            if shifted_key != entry.key
                && !base_entries.iter().any(|entry| entry.key == shifted_key)
            {
                let transparent_shifted_key = left_alt_passthrough_key(&shifted_key);
                blocks.extend([
                    format!("      {}:", yaml_key(&transparent_shifted_key)),
                    format!("        - {}", yaml_key(&shifted_key)),
                ]);
            }
            blocks.extend([
                format!("      {}:", yaml_key(&entry.key)),
                format!(
                    "        - launch: {}",
                    json_argv(&[path_string(executable), "paste".to_owned(), symbol,])
                ),
            ]);
        }
        if !prefix_entries.is_empty() {
            blocks.extend([
                String::new(),
                format!(
                    "  - name: Layout - {} ({} prefix)",
                    layout.name, layout.prefix
                ),
                format!("    mode: {}", prefix_mode(layout)),
                "    exact_match: true".to_owned(),
                "    remap:".to_owned(),
                "      Esc:".to_owned(),
                format!("        - set_mode: {}", layout.mode),
                format!(
                    "        - launch: {}",
                    overlay_show_argv(executable, &layout.id, "base")
                ),
                format!("      {}:", yaml_key(&layout.prefix)),
                format!("        - set_mode: {}", layout.mode),
                format!(
                    "        - launch: {}",
                    overlay_show_argv(executable, &layout.id, "base")
                ),
                format!("        - {}", yaml_key(&layout.prefix)),
            ]);
            for (key, entry) in prefix_entries {
                let symbol = entry.symbol.replace("\\n", "\n");
                blocks.extend([
                    format!("      {}:", yaml_key(key)),
                    format!("        - set_mode: {}", layout.mode),
                    format!(
                        "        - launch: {}",
                        json_argv(&[
                            path_string(executable),
                            "paste".to_owned(),
                            "--overlay-reset".to_owned(),
                            layout.id.clone(),
                            symbol,
                        ])
                    ),
                ]);
            }
        }
    }
    blocks.join("\n").trim_start_matches('\n').to_owned()
}

fn prefix_mode(layout: &Layout) -> String {
    format!("{}_{}_prefix", layout.mode, slug(&layout.prefix))
}

fn overlay_show_argv(executable: &Path, layout: &str, view: &str) -> String {
    json_argv(&[
        path_string(executable),
        "overlay".to_owned(),
        "show".to_owned(),
        layout.to_owned(),
        "--view".to_owned(),
        view.to_owned(),
    ])
}

fn generate_personal_info(
    config: &Config,
    root: &Path,
    executable: &Path,
    config_text: &str,
) -> Result<String> {
    let info_path = config.info_file();
    let text = fs::read_to_string(&info_path)
        .with_context(|| format!("could not read {}", info_path.display()))?;
    let info: Value = serde_json::from_str(&text)
        .with_context(|| format!("could not parse {}", info_path.display()))?;
    let object = info
        .as_object()
        .context("personal information file must contain a JSON object")?;
    let categories = personal_categories(object)?;
    let template_path = root.join("templates/xremap_personal_info_block.tmpl");
    let template = fs::read_to_string(&template_path)
        .with_context(|| format!("could not read {}", template_path.display()))?;
    let block = template
        .replace(
            "${trigger_block}",
            &render_info_trigger(&categories, executable),
        )
        .replace(
            "${layer0_block}",
            &render_info_layer_zero(&categories, object, executable),
        )
        .replace(
            "${layers_block}",
            &render_info_layers(&categories, object, executable)?,
        );
    replace_generated_block(
        config_text,
        &[OLD_INFO_BEGIN, INFO_BEGIN],
        INFO_END,
        INFO_BEGIN,
        block.trim_end(),
    )
}

#[derive(Debug, Clone)]
struct Category {
    name: String,
    selector: String,
    mode: String,
}

fn personal_categories(info: &Map<String, Value>) -> Result<Vec<Category>> {
    let mut used = BTreeMap::new();
    let mut categories = Vec::new();
    for (name, value) in info {
        if !value.is_object() {
            continue;
        }
        let selector = derived_key(name).with_context(|| {
            format!("cannot derive selector for personal-information category '{name}'")
        })?;
        if let Some(previous) = used.insert(selector.clone(), name.clone()) {
            bail!(
                "duplicate personal-information selector '{selector}' for '{previous}' and '{name}'"
            );
        }
        let mode = match name.as_str() {
            "eMail" => "mail_layer".to_owned(),
            "Name" => "name_layer".to_owned(),
            "Phone" => "phone_layer".to_owned(),
            "Orcid" => "orcid_layer".to_owned(),
            _ => format!("{}_layer", slug(name)),
        };
        categories.push(Category {
            name: name.clone(),
            selector,
            mode,
        });
    }
    Ok(categories)
}

fn render_info_trigger(categories: &[Category], executable: &Path) -> String {
    let body = format!(
        " {}",
        categories
            .iter()
            .map(|category| category.name.as_str())
            .collect::<Vec<_>>()
            .join(" \\n ")
    );
    [
        "  - name: Personal Data Injection Trigger".to_owned(),
        "    remap:".to_owned(),
        "      F23:".to_owned(),
        "        remap:".to_owned(),
        "          # If tapped twice, clear the screen".to_owned(),
        "          F23:".to_owned(),
        "            - set_mode: insert".to_owned(),
        format!(
            "            - launch: {}",
            notify_argv(executable, "Insertion modes", &body, 5000)
        ),
        "        timeout_millis: 200".to_owned(),
        "        timeout_key: F23".to_owned(),
    ]
    .join("\n")
}

fn escape_block(executable: &Path) -> Vec<String> {
    vec![
        "      Esc:".to_owned(),
        "        - set_mode: default".to_owned(),
        format!(
            "        - launch: {}",
            notify_argv(executable, "Injection mode", "OFF", 2000)
        ),
    ]
}

fn render_info_layer_zero(
    categories: &[Category],
    info: &Map<String, Value>,
    executable: &Path,
) -> String {
    let mut lines = vec![
        "  - name: Personal Data Injection Layer 0".to_owned(),
        "    mode: insert".to_owned(),
        "    remap:".to_owned(),
    ];
    lines.extend(escape_block(executable));
    for category in categories {
        let entries = info[&category.name]
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let body = if entries.is_empty() {
            String::new()
        } else {
            format!(" {}", entries.join(" \\n "))
        };
        lines.extend([
            format!("      {}:", yaml_key(&category.selector)),
            format!("        - set_mode: {}", category.mode),
            format!(
                "        - launch: {}",
                notify_argv(
                    executable,
                    &format!("{} available", category.name),
                    &body,
                    10000,
                )
            ),
        ]);
    }
    lines.join("\n")
}

fn render_info_layers(
    categories: &[Category],
    info: &Map<String, Value>,
    executable: &Path,
) -> Result<String> {
    let mut blocks = Vec::new();
    for category in categories {
        let Some(root) = info[&category.name].as_object() else {
            continue;
        };
        let mut queue = VecDeque::from([(Vec::<String>::new(), root)]);
        while let Some((path, node)) = queue.pop_front() {
            if node.is_empty() {
                continue;
            }
            let keymap = strict_entry_keys(node.keys().map(String::as_str), &category.name)?;
            let label = if path.is_empty() {
                category.name.clone()
            } else {
                format!("{} / {}", category.name, path.join(" / "))
            };
            blocks.extend([
                String::new(),
                format!("  - name: {label} layer"),
                format!("    mode: {}", mode_for_path(category, &path)),
                "    remap:".to_owned(),
            ]);
            blocks.extend(escape_block(executable));
            for (entry_name, value) in node {
                let key = &keymap[entry_name];
                let mut child_path = path.clone();
                child_path.push(entry_name.clone());
                if value.is_string() {
                    let mut argv = vec![
                        path_string(executable),
                        "info".to_owned(),
                        category.name.clone(),
                    ];
                    argv.extend(child_path.iter().cloned());
                    blocks.extend([
                        format!("      {}:", yaml_key(key)),
                        "        - set_mode: default".to_owned(),
                        format!("        - launch: {}", json_argv(&argv)),
                    ]);
                } else if let Some(child) = value.as_object()
                    && !child.is_empty()
                {
                    queue.push_back((child_path.clone(), child));
                    let body = format!(
                        " {}",
                        child
                            .keys()
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(" \\n ")
                    );
                    blocks.extend([
                        format!("      {}:", yaml_key(key)),
                        format!(
                            "        - set_mode: {}",
                            mode_for_path(category, &child_path)
                        ),
                        format!(
                            "        - launch: {}",
                            notify_argv(
                                executable,
                                &format!("{} / {}", category.name, child_path.join(" / ")),
                                &body,
                                10000,
                            )
                        ),
                    ]);
                }
            }
        }
    }
    Ok(blocks.join("\n").trim_start_matches('\n').to_owned())
}

fn strict_entry_keys<'a>(
    names: impl Iterator<Item = &'a str>,
    category: &str,
) -> Result<BTreeMap<String, String>> {
    let mut output = BTreeMap::new();
    let mut used = BTreeMap::new();
    for name in names {
        let key = derived_key(name).with_context(|| {
            format!("cannot derive key for entry '{name}' in category '{category}'")
        })?;
        if let Some(previous) = used.insert(key.clone(), name.to_owned()) {
            bail!(
                "duplicate entry key '{key}' in category '{category}' for '{previous}' and '{name}'"
            );
        }
        output.insert(name.to_owned(), key);
    }
    Ok(output)
}

fn derived_key(value: &str) -> Option<String> {
    value
        .chars()
        .find(char::is_ascii_digit)
        .or_else(|| value.chars().find(char::is_ascii_uppercase))
        .map(|character| character.to_string())
}

fn mode_for_path(category: &Category, path: &[String]) -> String {
    if path.is_empty() {
        category.mode.clone()
    } else {
        format!("{}_{}", category.mode, slug(&path.join("_")))
    }
}

fn replace_generated_block(
    text: &str,
    begin_markers: &[&str],
    end_marker: &str,
    new_begin: &str,
    body: &str,
) -> Result<String> {
    let mut offset = 0;
    let mut begin = None;
    let mut end = None;
    let mut indent = String::new();
    for line_with_newline in text.split_inclusive('\n') {
        let line = line_with_newline.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start();
        if begin.is_none() && begin_markers.contains(&trimmed) {
            begin = Some(offset);
            indent = line[..line.len() - trimmed.len()].to_owned();
        } else if begin.is_some() && trimmed == end_marker {
            end = Some(offset + line.len());
            break;
        }
        offset += line_with_newline.len();
    }
    let begin = begin.context("generated block begin marker was not found")?;
    let end = end.context("generated block end marker was not found")?;
    let replacement = format!(
        "{indent}{new_begin}\n{}\n{indent}{end_marker}",
        body.trim_end()
    );
    Ok(format!("{}{}{}", &text[..begin], replacement, &text[end..]))
}

fn yaml_key(value: &str) -> String {
    if value.chars().count() == 1 && value.chars().all(|character| character.is_ascii_digit()) {
        return format!("\"{value}\"");
    }
    if value.chars().enumerate().all(|(index, character)| {
        if index == 0 {
            character.is_ascii_alphabetic() || character == '_'
        } else {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
        }
    }) {
        value.to_owned()
    } else {
        serde_json::to_string(value).expect("string serialization cannot fail")
    }
}

fn shifted_key(key: &str) -> String {
    if key.starts_with("Shift-") {
        key.to_owned()
    } else {
        format!("Shift-{key}")
    }
}

fn left_alt_passthrough_key(key: &str) -> String {
    if key.starts_with("Alt_L-") {
        key.to_owned()
    } else {
        format!("Alt_L-{key}")
    }
}

fn left_alt_passthrough_value(key: &str) -> String {
    key.strip_prefix("Alt_L-").unwrap_or(key).to_owned()
}

fn notify_argv(executable: &Path, title: &str, body: &str, timeout_ms: u32) -> String {
    json_argv(&[
        path_string(executable),
        "notify".to_owned(),
        "--title".to_owned(),
        title.to_owned(),
        "--timeout-ms".to_owned(),
        timeout_ms.to_string(),
        body.replace("\\n", "\n"),
    ])
}

fn json_argv(parts: &[String]) -> String {
    format!(
        "[{}]",
        parts
            .iter()
            .map(|part| serde_json::to_string(part).expect("argument serialization cannot fail"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn resolve_executable(config: &Config) -> Result<PathBuf> {
    if let Some(path) = &config.xremap.executable {
        return Ok(path.clone());
    }
    if let Some(path) = env::var_os("PATH").and_then(|path| {
        env::split_paths(&path)
            .map(|directory| directory.join("xretype"))
            .find(|candidate| candidate.is_file())
    }) {
        return Ok(path);
    }
    if let Some(home) = dirs::home_dir() {
        let candidate = home.join(".cargo/bin/xretype");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    env::current_exe().context("could not determine xretype executable path")
}

fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("output path has no parent directory")?;
    let temporary = parent.join(format!(
        ".{}.xretype-{}-{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("output"),
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .with_context(|| format!("could not create {}", temporary.display()))?;
        file.write_all(contents)?;
        if let Ok(metadata) = fs::metadata(path) {
            file.set_permissions(fs::Permissions::from_mode(metadata.permissions().mode()))?;
        }
        file.sync_all()?;
        fs::rename(&temporary, path)
            .with_context(|| format!("could not replace {} atomically", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::xremap::{Layout, LayoutEntry};

    use super::{
        left_alt_passthrough_key, left_alt_passthrough_value, render_layout_layers,
        replace_generated_block, shifted_key, yaml_key,
    };

    #[test]
    fn replaces_old_markers_without_touching_surrounding_text() {
        let input = "before\n  # OLD\nold body\n  # END\nafter\n";
        let output =
            replace_generated_block(input, &["# OLD"], "# END", "# NEW", "new body").unwrap();
        assert_eq!(output, "before\n  # NEW\nnew body\n  # END\nafter\n");
    }

    #[test]
    fn session_block_escapes_to_the_default_mode_before_any_launch() {
        let block = super::render_session(Path::new("/opt/xretype/bin/xretype"));
        // Printable keys go through the lightweight client, never the full CLI.
        assert!(block.contains(r#"- launch: ["/opt/xretype/bin/xretype-key", "a"]"#));
        assert!(block.contains(r#"- launch: ["/opt/xretype/bin/xretype-key", "A"]"#));
        assert!(block.contains(r#"- launch: ["/opt/xretype/bin/xretype-key", "\\"]"#));
        assert!(block.contains(r#"- launch: ["/opt/xretype/bin/xretype-key", "\""]"#));
        // Esc and commit return xremap to the default mode first, so a daemon
        // failure can never leave the keyboard captured.
        for key in ["Esc", "Ctrl-Enter"] {
            let start = block.find(&format!("      {key}:\n")).unwrap();
            let body: Vec<&str> = block[start..].lines().skip(1).take(2).collect();
            assert_eq!(body[0].trim(), "- set_mode: default", "{key}");
            assert!(body[1].contains("xretype-key"), "{key}");
        }
        // The trigger enters the mode before it asks the daemon to open.
        let trigger = block.split("XReType Session\n").next().unwrap();
        assert!(
            trigger.find("set_mode: xretype_session").unwrap() < trigger.find("launch").unwrap()
        );
    }

    #[test]
    fn session_block_is_generated_only_where_its_markers_exist() {
        use super::{SESSION_BEGIN, has_marker};
        assert!(!has_marker("keymap:\n  - name: x\n", SESSION_BEGIN));
        assert!(has_marker(
            &format!("keymap:\n  {SESSION_BEGIN}\n"),
            SESSION_BEGIN
        ));
    }

    #[test]
    fn quotes_yaml_keys() {
        assert_eq!(yaml_key("8"), "\"8\"");
        assert_eq!(yaml_key("Shift-a"), "Shift-a");
        assert_eq!(shifted_key("a"), "Shift-a");
        assert_eq!(left_alt_passthrough_key("a"), "Alt_L-a");
        assert_eq!(left_alt_passthrough_key("Shift-a"), "Alt_L-Shift-a");
        assert_eq!(left_alt_passthrough_value("Alt_L-Shift-a"), "Shift-a");
    }

    #[test]
    fn renders_exact_matching_for_base_and_prefix_modes() {
        let layout = Layout {
            path: "logic.yml".into(),
            id: "logic".to_owned(),
            name: "Logic".to_owned(),
            selector: "L".to_owned(),
            mode: "logic_layer".to_owned(),
            prefix: "Space".to_owned(),
            entries: vec![
                LayoutEntry {
                    key: "a".to_owned(),
                    symbol: "∧".to_owned(),
                    label: None,
                },
                LayoutEntry {
                    key: "Space-a".to_owned(),
                    symbol: "∀".to_owned(),
                    label: None,
                },
            ],
            columns: 3,
        };

        let output = render_layout_layers(&[layout], Path::new("/bin/xretype"));
        assert!(output.contains("mode: logic_layer_space_prefix"));
        assert_eq!(output.matches("    exact_match: true").count(), 2);
        assert!(!output.contains("Alt-Space:"));
        assert!(output.contains("Alt_L-a:\n        - a"));
        assert!(output.contains("Alt_L-Shift-a:\n        - Shift-a"));
        assert!(
            output.contains("Shift-a:\n        - launch: [\"/bin/xretype\", \"paste\", \"∀\"]")
        );
        assert!(output.contains("overlay-reset\", \"logic\", \"∀\""));
        assert!(output.contains("Space:\n        - set_mode: logic_layer"));
    }

    #[test]
    fn exact_shift_entry_is_still_rendered() {
        let layout = Layout {
            path: "math.yml".into(),
            id: "math".to_owned(),
            name: "Math".to_owned(),
            selector: "M".to_owned(),
            mode: "math_layer".to_owned(),
            prefix: "Space".to_owned(),
            entries: vec![
                LayoutEntry {
                    key: "a".to_owned(),
                    symbol: "α".to_owned(),
                    label: None,
                },
                LayoutEntry {
                    key: "Shift-a".to_owned(),
                    symbol: "Α".to_owned(),
                    label: None,
                },
            ],
            columns: 3,
        };

        let output = render_layout_layers(&[layout], Path::new("/bin/xretype"));
        assert!(output.contains("    exact_match: true"));
        assert_eq!(output.matches("\n      Shift-a:\n").count(), 1);
        assert_eq!(output.matches("\n      Alt_L-Shift-a:\n").count(), 1);
        assert!(
            output
                .contains("      Shift-a:\n        - launch: [\"/bin/xretype\", \"paste\", \"Α\"]")
        );
    }

    #[test]
    fn left_alt_is_transparent_for_native_shifted_keys() {
        let layout = Layout {
            path: "math.yml".into(),
            id: "math".to_owned(),
            name: "Math".to_owned(),
            selector: "M".to_owned(),
            mode: "math_layer".to_owned(),
            prefix: "Space".to_owned(),
            entries: vec![LayoutEntry {
                key: "8".to_owned(),
                symbol: "≤".to_owned(),
                label: None,
            }],
            columns: 3,
        };

        let output = render_layout_layers(&[layout], Path::new("/bin/xretype"));
        assert!(output.contains("Alt_L-8:\n        - \"8\""));
        assert!(output.contains("Alt_L-Shift-8:\n        - Shift-8"));
        assert!(!output.contains("\n      Shift-8:\n"));
    }
}
