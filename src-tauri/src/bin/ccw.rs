use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use cc_switch_lib::{
    get_app_config_dir, get_current_provider, AppState, AppType, Database,
    ProviderService,
};

#[derive(Parser)]
#[command(
    name = "ccw",
    about = "Claude Code config switcher (WSL / cross-platform)",
    version,
    after_help = "Any arguments after the provider name (or any arguments at all when no provider is given) are forwarded verbatim to `claude`, e.g. `ccw my-model --resume <id>` or `ccw --resume <id>`."
)]
struct Cli {
    /// Path to cc-switch.db (auto-detected on WSL if omitted)
    ///
    /// Must appear before the provider name / subcommand; once a provider name or
    /// any other argument appears, the rest is forwarded to `claude`.
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    /// Provider ID or name to use temporarily for this session only (name match
    /// is case-insensitive). Writes its live config, launches `claude` in the
    /// current directory, then restores the previous live config on exit. Only
    /// used when no subcommand is given.
    name: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// List all Claude providers
    List,
    /// Show the current active provider
    Current,
    /// Switch to a provider (and optionally launch claude)
    Use {
        /// Provider ID or name to switch to (name match is case-insensitive)
        id_or_name: String,
        /// Launch `claude` after switching
        #[arg(long)]
        launch: bool,
    },
}

/// On WSL, attempt to locate the Windows user's cc-switch.db
fn detect_wsl_db_path() -> Option<PathBuf> {
    // Quick check: are we on WSL?
    if !std::path::Path::new("/mnt/c/Users").exists() {
        return None;
    }
    // Find the first user directory that has .cc-switch/cc-switch.db
    if let Ok(entries) = std::fs::read_dir("/mnt/c/Users") {
        for entry in entries.flatten() {
            let db = entry.path().join(".cc-switch/cc-switch.db");
            if db.exists() {
                return Some(db);
            }
        }
    }
    None
}

fn resolve_db_path(cli_path: Option<PathBuf>) -> PathBuf {
    if let Some(p) = cli_path {
        return p;
    }
    if let Some(p) = detect_wsl_db_path() {
        return p;
    }
    // Default: ~/.cc-switch/cc-switch.db (works on Windows / native Linux)
    get_app_config_dir().join("cc-switch.db")
}

fn list_providers(db: &Database) -> Result<(), Box<dyn std::error::Error>> {
    let providers = db.get_all_providers("claude")?;
    if providers.is_empty() {
        println!("No Claude providers found.");
        return Ok(());
    }

    // Get current provider ID from settings
    let current_id = get_current_provider(&AppType::Claude);

    println!("{:<40} {:<30} {}", "ID", "Name", "Status");
    println!("{}", "-".repeat(80));
    for (id, provider) in &providers {
        let marker = if current_id.as_ref() == Some(id) {
            "← current"
        } else {
            ""
        };
        println!("{:<40} {:<30} {}", id, provider.name, marker);
    }
    Ok(())
}

fn show_current() {
    match get_current_provider(&AppType::Claude) {
        Some(id) => println!("{id}"),
        None => println!("(none)"),
    }
}

/// Launch `claude` with the current global settings (no changes to any config).
///
/// `extra_args` are forwarded verbatim to `claude` (e.g. `--resume <id>`).
fn launch_claude(extra_args: &[String]) {
    let status = Command::new("claude").args(extra_args).status();
    match status {
        Ok(s) if !s.success() => {
            eprintln!("claude exited with status: {s}");
        }
        Err(e) => {
            eprintln!("Failed to launch claude: {e}");
            eprintln!("Make sure 'claude' is in your PATH.");
        }
        _ => {}
    }
}

/// Resolve a user-provided selector (ID or name) to a provider ID.
///
/// Matching order:
/// 1. Exact provider ID.
/// 2. Case-insensitive exact name match.
/// 3. Case-insensitive name prefix / substring match (only if unique).
fn resolve_provider_id(db: &Database, selector: &str) -> Result<String, String> {
    let providers = db
        .get_all_providers("claude")
        .map_err(|e| format!("Failed to read providers: {e}"))?;

    // 1. Exact ID.
    if providers.contains_key(selector) {
        return Ok(selector.to_string());
    }

    let needle = selector.to_lowercase();

    // 2. Case-insensitive exact name match.
    let exact: Vec<&String> = providers
        .iter()
        .filter(|(_, p)| p.name.to_lowercase() == needle)
        .map(|(id, _)| id)
        .collect();
    match exact.len() {
        1 => return Ok(exact[0].clone()),
        0 => {}
        _ => {
            let names = exact
                .iter()
                .map(|id| providers[*id].name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "Multiple providers share the name \"{selector}\": {names}. Use the ID instead."
            ));
        }
    }

    // 3. Case-insensitive substring match (must be unique).
    let fuzzy: Vec<&String> = providers
        .iter()
        .filter(|(_, p)| p.name.to_lowercase().contains(&needle))
        .map(|(id, _)| id)
        .collect();
    match fuzzy.len() {
        1 => Ok(fuzzy[0].clone()),
        0 => Err(format!(
            "No Claude provider matches ID or name \"{selector}\"."
        )),
        _ => {
            let names = fuzzy
                .iter()
                .map(|id| providers[*id].name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "Multiple providers match \"{selector}\": {names}. Provide a more specific name or use the ID."
            ))
        }
    }
}

fn switch_provider(
    state: &AppState,
    id_or_name: &str,
    launch: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let id = resolve_provider_id(&state.db, id_or_name).map_err(|e| {
        // Surface resolution errors with a helpful hint to run `ccw list`.
        eprintln!("{e}");
        eprintln!("Hint: run `ccw list` to see available providers.");
        e
    })?;

    let resolved_name = state
        .db
        .get_all_providers("claude")
        .ok()
        .and_then(|p| p.get(&id).map(|v| v.name.clone()))
        .unwrap_or_else(|| id.clone());

    let result = ProviderService::switch(state, AppType::Claude, &id)?;
    if id_or_name == id {
        println!("✓ Switched to {id}");
    } else {
        println!("✓ Switched to {resolved_name} ({id})");
    }
    for w in &result.warnings {
        eprintln!("  warning: {w}");
    }

    if launch {
        println!("Launching claude...");
        let status = Command::new("claude").status();
        match status {
            Ok(s) if !s.success() => {
                eprintln!("claude exited with status: {s}");
            }
            Err(e) => {
                eprintln!("Failed to launch claude: {e}");
                eprintln!("Make sure 'claude' is in your PATH.");
            }
            _ => {}
        }
    }
    Ok(())
}

/// Temporary session use: write the selected provider's config to a temp file,
/// launch `claude --settings <tmpfile>` so it uses the provider while still
/// reading the user's existing `~/.claude/` for theme, MCP, etc.
///
/// This leaves the global `~/.claude/settings.json` completely untouched — other
/// windows / processes continue to use whatever provider was active before.
fn temporary_use(
    state: &AppState,
    id_or_name: &str,
    extra_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let id = resolve_provider_id(&state.db, id_or_name).map_err(|e| {
        eprintln!("{e}");
        eprintln!("Hint: run `ccw list` to see available providers.");
        e
    })?;

    // Build the effective config (common-config merged, sanitized) without
    // writing it to any file.
    let config = ProviderService::build_provider_live_config(state, AppType::Claude, &id)?;

    // Write the config to a temp file. Using a named temp file so we can pass
    // its path to claude --settings; it auto-deletes when the handle is dropped.
    let tmpfile = tempfile::NamedTempFile::new()
        .map_err(|e| format!("Failed to create temp file: {e}"))?;
    std::fs::write(
        tmpfile.path(),
        serde_json::to_string_pretty(&config)
            .map_err(|e| format!("Failed to serialize config: {e}"))?,
    )
    .map_err(|e| format!("Failed to write temp config: {e}"))?;

    println!(
        "✓ Temporary session: using {} ({id}). Global config unchanged.",
        provider_display_name(&state.db, &id, id_or_name)
    );

    // Print the temp config path (matching cc-switch GUI behavior).
    eprintln!("Using provider-specific claude config:");
    eprintln!("{}", tmpfile.path().display());

    // Launch claude with --settings pointing to the temp config file.
    // This overrides only the settings; claude still reads ~/.claude/ for
    // theme, MCP, and other user preferences. Any user-supplied extra args
    // (e.g. `--resume <id>`) are appended after --settings and forwarded
    // verbatim. Inherit stdio so claude takes over the terminal. Block until
    // it exits.
    let settings_arg = format!("--settings={}", tmpfile.path().display());
    let launch_result = Command::new("claude")
        .arg(&settings_arg)
        .args(extra_args)
        .status();

    // tmpfile is dropped here, automatically cleaning up the temp file.

    match launch_result {
        Ok(s) if !s.success() => {
            eprintln!("claude exited with status: {s}");
        }
        Err(e) => {
            eprintln!("Failed to launch claude: {e}");
            eprintln!("Make sure 'claude' is in your PATH.");
        }
        _ => {}
    }

    Ok(())
}

/// Look up a provider's name for display, falling back to its ID.
fn provider_display_name(db: &Database, id: &str, fallback: &str) -> String {
    db.get_all_providers("claude")
        .ok()
        .and_then(|p| p.get(id).map(|v| v.name.clone()))
        .unwrap_or_else(|| fallback.to_string())
}

/// Whether a leading positional token should be routed to clap as a subcommand
/// instead of being treated as a provider name or a claude passthrough arg.
///
/// `help` is included because clap auto-registers a `help` subcommand. Keep in
/// sync with the `Commands` enum above (plus clap's built-in `help`).
fn is_known_subcommand(tok: &str) -> bool {
    matches!(tok, "list" | "current" | "use" | "help")
}

/// Result of splitting raw argv: `ccw` tokens are parsed by clap, `pass` tokens
/// are forwarded verbatim to the `claude` subprocess.
struct SplitArgs {
    ccw: Vec<String>,
    pass: Vec<String>,
}

/// Split raw argv (excluding the program name) into tokens clap should parse and
/// tokens to forward to `claude`.
///
/// Routing:
///   ccw [--db <path>]... [<provider> <claude-args...>]
///   ccw [--db <path>]... [<claude-args...>]      (no provider name)
///   ccw [--db <path>]... <subcommand> ...
///
/// ccw's own flags (`--db`, `-h`/`--help`, `-V`/`--version`) are recognized only
/// *before* the provider name / subcommand. After the first remaining token,
/// everything is forwarded to `claude` so claude flags like `--resume` pass
/// through untouched. This avoids clap trying to interpret claude's flags.
fn split_argv(raw: Vec<String>) -> SplitArgs {
    let mut ccw = Vec::new();
    let mut pass = Vec::new();
    let mut iter = raw.into_iter().peekable();

    // 1. Peel leading ccw-only flags so they reach clap, not claude.
    while let Some(tok) = iter.peek().cloned() {
        if tok == "--db" {
            ccw.push(iter.next().unwrap());
            // --db takes a separate value; forward it to clap as well. If
            // missing, clap will report the error.
            if let Some(v) = iter.next() {
                ccw.push(v);
            }
        } else if tok.starts_with("--db=")
            || matches!(tok.as_str(), "-h" | "--help" | "-V" | "--version")
        {
            // Single-token ccw flags: forward verbatim to clap.
            ccw.push(iter.next().unwrap());
        } else {
            break;
        }
    }

    // 2. Route the remaining tokens.
    match iter.peek().cloned().as_deref() {
        // Bare `ccw [flags]` — nothing left.
        None => {}
        // Known subcommand → clap handles the rest (subcommands don't forward).
        Some(tok) if is_known_subcommand(tok) => ccw.extend(iter),
        // First remaining token is a flag → no provider name; all is passthrough.
        Some(tok) if tok.starts_with('-') => pass.extend(iter),
        // Provider name → clap; everything after is forwarded to claude.
        Some(_) => {
            ccw.push(iter.next().unwrap());
            pass.extend(iter);
        }
    }

    SplitArgs { ccw, pass }
}

fn main() {
    // Split raw argv: ccw-owned flags/subcommands go to clap, everything else
    // (claude args like `--resume <id>`) is forwarded verbatim to `claude`.
    let split = split_argv(std::env::args().skip(1).collect());

    let cli = Cli::parse_from(std::iter::once("ccw".to_string()).chain(split.ccw));

    let db_path = resolve_db_path(cli.db);

    if !db_path.exists() {
        eprintln!("Database not found: {}", db_path.display());
        eprintln!("Hint: use --db <path> to specify the cc-switch.db location.");
        std::process::exit(1);
    }

    let db = match Database::open(&db_path) {
        Ok(db) => Arc::new(db),
        Err(e) => {
            eprintln!("Failed to open database: {e}");
            std::process::exit(1);
        }
    };

    // Subcommand takes precedence when the token matched a known subcommand.
    match cli.command {
        Some(Commands::List) => {
            if let Err(e) = list_providers(&db) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        Some(Commands::Current) => {
            show_current();
        }
        Some(Commands::Use {
            id_or_name,
            launch,
        }) => {
            let state = AppState::new(db);
            if let Err(e) = switch_provider(&state, &id_or_name, launch) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        None => {
            if let Some(name) = cli.name {
                // Bare provider name → temporary session use, forwarding any
                // extra args (e.g. `--resume <id>`) to claude.
                let state = AppState::new(db);
                if let Err(e) = temporary_use(&state, &name, &split.pass) {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            } else {
                // No provider name → just launch claude with any forwarded args.
                launch_claude(&split.pass);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cc_switch_lib::Provider;
    use serde_json::json;
    use tempfile::NamedTempFile;

    fn seeded_db() -> Database {
        let file = NamedTempFile::new().unwrap().into_temp_path();
        let db = Database::open(&file).unwrap();
        let mk = |id: &str, name: &str| {
            Provider::with_id(id.to_string(), name.to_string(), json!({}), None)
        };
        db.save_provider("claude", &mk("alpha-1", "Alpha")).unwrap();
        db.save_provider("claude", &mk("beta-2", "Beta")).unwrap();
        db.save_provider("claude", &mk("gamma-3", "Gamma Shop")).unwrap();
        db.save_provider("claude", &mk("delta-4", "Alpha")).unwrap();
        db
    }

    #[test]
    fn resolves_exact_id() {
        let db = seeded_db();
        assert_eq!(resolve_provider_id(&db, "alpha-1").unwrap(), "alpha-1");
        assert_eq!(resolve_provider_id(&db, "gamma-3").unwrap(), "gamma-3");
    }

    #[test]
    fn resolves_exact_name_case_insensitively() {
        let db = seeded_db();
        assert_eq!(resolve_provider_id(&db, "Beta").unwrap(), "beta-2");
        assert_eq!(resolve_provider_id(&db, "beta").unwrap(), "beta-2");
        assert_eq!(resolve_provider_id(&db, "BETA").unwrap(), "beta-2");
    }

    #[test]
    fn resolves_unique_substring_case_insensitively() {
        let db = seeded_db();
        // "shop" only appears in "Gamma Shop"
        assert_eq!(resolve_provider_id(&db, "shop").unwrap(), "gamma-3");
        assert_eq!(resolve_provider_id(&db, "SHOP").unwrap(), "gamma-3");
    }

    #[test]
    fn errors_on_ambiguous_name() {
        let db = seeded_db();
        // Two providers are named "Alpha" (exact, case-insensitive) → ambiguous.
        assert!(resolve_provider_id(&db, "alpha").is_err());
        assert!(resolve_provider_id(&db, "Alpha").is_err());
    }

    #[test]
    fn errors_on_ambiguous_substring() {
        let db = seeded_db();
        // "a" is a substring of both "Alpha" and "Gamma Shop" → ambiguous.
        assert!(resolve_provider_id(&db, "a").is_err());
    }

    #[test]
    fn errors_when_no_match() {
        let db = seeded_db();
        assert!(resolve_provider_id(&db, "nonexistent").is_err());
        assert!(resolve_provider_id(&db, "zzz").is_err());
    }

    // --- split_argv: claude passthrough routing ---

    fn strs(v: &[String]) -> Vec<&str> {
        v.iter().map(|s| s.as_str()).collect()
    }

    #[test]
    fn split_no_args() {
        let s = split_argv(vec![]);
        assert!(s.ccw.is_empty());
        assert!(s.pass.is_empty());
    }

    #[test]
    fn split_bare_provider_no_passthrough() {
        let s = split_argv(vec!["my-model".into()]);
        assert_eq!(strs(&s.ccw), ["my-model"]);
        assert!(s.pass.is_empty());
    }

    #[test]
    fn split_forwards_flags_after_provider() {
        let s = split_argv(vec!["my-model".into(), "--resume".into(), "asd".into()]);
        assert_eq!(strs(&s.ccw), ["my-model"]);
        assert_eq!(strs(&s.pass), ["--resume", "asd"]);
    }

    #[test]
    fn split_flags_without_provider_all_passthrough() {
        // `ccw --resume asd` → no provider name, all args forwarded to claude.
        let s = split_argv(vec!["--resume".into(), "asd".into()]);
        assert!(s.ccw.is_empty());
        assert_eq!(strs(&s.pass), ["--resume", "asd"]);
    }

    #[test]
    fn split_single_flag_passthrough() {
        let s = split_argv(vec!["--resume".into()]);
        assert!(s.ccw.is_empty());
        assert_eq!(strs(&s.pass), ["--resume"]);
    }

    #[test]
    fn split_short_flag_with_value() {
        let s = split_argv(vec!["my-model".into(), "-p".into(), "hello world".into()]);
        assert_eq!(strs(&s.ccw), ["my-model"]);
        assert_eq!(strs(&s.pass), ["-p", "hello world"]);
    }

    #[test]
    fn split_db_flag_peeled_before_provider() {
        let s = split_argv(vec![
            "--db".into(),
            "/tmp/x".into(),
            "my-model".into(),
            "--resume".into(),
            "z".into(),
        ]);
        assert_eq!(strs(&s.ccw), ["--db", "/tmp/x", "my-model"]);
        assert_eq!(strs(&s.pass), ["--resume", "z"]);
    }

    #[test]
    fn split_db_equals_form_peeled() {
        let s = split_argv(vec!["--db=/tmp/x".into(), "--resume".into(), "z".into()]);
        assert_eq!(strs(&s.ccw), ["--db=/tmp/x"]);
        assert_eq!(strs(&s.pass), ["--resume", "z"]);
    }

    #[test]
    fn split_db_after_provider_is_passthrough() {
        // --db after the provider name is forwarded to claude; ccw flags must
        // come first.
        let s = split_argv(vec!["my-model".into(), "--db".into(), "/tmp/x".into()]);
        assert_eq!(strs(&s.ccw), ["my-model"]);
        assert_eq!(strs(&s.pass), ["--db", "/tmp/x"]);
    }

    #[test]
    fn split_subcommand_routed_to_clap() {
        let s = split_argv(vec!["use".into(), "beta".into(), "--launch".into()]);
        assert_eq!(strs(&s.ccw), ["use", "beta", "--launch"]);
        assert!(s.pass.is_empty());
    }

    #[test]
    fn split_help_and_version_routed_to_clap() {
        let s = split_argv(vec!["--help".into()]);
        assert_eq!(strs(&s.ccw), ["--help"]);
        assert!(s.pass.is_empty());

        let s = split_argv(vec!["-V".into()]);
        assert_eq!(strs(&s.ccw), ["-V"]);
        assert!(s.pass.is_empty());
    }

    #[test]
    fn split_help_after_provider_is_passthrough() {
        // `ccw my-model --help` shows claude's help, not ccw's.
        let s = split_argv(vec!["my-model".into(), "--help".into()]);
        assert_eq!(strs(&s.ccw), ["my-model"]);
        assert_eq!(strs(&s.pass), ["--help"]);
    }
}
