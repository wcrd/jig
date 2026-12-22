pub mod conflict;
pub mod diff;
pub mod jj_cli;
pub mod landed;
pub mod layout;
pub mod menu;
pub mod repo;
pub mod resolve_tool;
pub mod split_tool;
pub mod windows;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::State;

/// The repo from the most recent log load per workspace, so diffs of any
/// commit in the log can be computed without reloading.
#[derive(Default)]
struct OpenRepos(Mutex<HashMap<PathBuf, Arc<repo::OpenRepo>>>);

/// A folder handed over by macOS (`open -a Jig.app <dir>`, or a drop on the
/// Dock icon) before the frontend was ready to hear about it.
#[derive(Default)]
struct OpenedRepo(Mutex<Option<String>>);

/// Rows beyond this are dropped; the frontend says the view is truncated.
const DEFAULT_LIMIT: usize = 20_000;

#[tauri::command]
async fn load_log(
    path: String,
    revset: Option<String>,
    limit: Option<usize>,
    repos: State<'_, OpenRepos>,
) -> Result<repo::LogResponse, String> {
    // jj-lib's futures aren't Send, so run them on a blocking thread.
    let (log, open) = tauri::async_runtime::spawn_blocking(move || {
        repo::load_log(
            &PathBuf::from(path),
            revset.as_deref(),
            limit.unwrap_or(DEFAULT_LIMIT),
        )
        .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())??;
    repos
        .0
        .lock()
        .unwrap()
        .insert(open.root.clone(), Arc::new(open));
    Ok(log)
}

/// The cached repo for a workspace, loading it if needed.
async fn open_repo(path: &str, repos: &OpenRepos) -> Result<Arc<repo::OpenRepo>, String> {
    let root = repo::find_workspace_root(&PathBuf::from(&path))
        .ok_or_else(|| format!("{path} is not inside a jj repository"))?;
    let open = repos.0.lock().unwrap().get(&root).cloned();
    let open = match open {
        Some(open) => open,
        None => {
            let (_, open) = tauri::async_runtime::spawn_blocking(move || {
                repo::load_log(&root, Some("none()"), 0).map_err(|e| format!("{e:#}"))
            })
            .await
            .map_err(|e| e.to_string())??;
            let open = Arc::new(open);
            repos
                .0
                .lock()
                .unwrap()
                .insert(open.root.clone(), open.clone());
            open
        }
    };
    Ok(open)
}

/// Runs a jj-lib future on a blocking thread (its futures aren't Send).
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || work().map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn commit_diff(
    path: String,
    commit_id: String,
    repos: State<'_, OpenRepos>,
) -> Result<diff::CommitDiff, String> {
    let open = open_repo(&path, &repos).await?;
    blocking(move || {
        pollster::block_on(diff::commit_diff(&open.repo, open.marker_style, &commit_id))
    })
    .await
}

#[tauri::command]
async fn compare_diff(
    path: String,
    from: String,
    to: String,
    repos: State<'_, OpenRepos>,
) -> Result<diff::CompareDiff, String> {
    let open = open_repo(&path, &repos).await?;
    blocking(move || {
        pollster::block_on(diff::compare_diff(&open.repo, open.marker_style, &from, &to))
    })
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn file_diff(
    path: String,
    from: Option<String>,
    to: String,
    file_path: String,
    source_path: Option<String>,
    force: bool,
    repos: State<'_, OpenRepos>,
) -> Result<diff::FileDiff, String> {
    let open = open_repo(&path, &repos).await?;
    blocking(move || {
        pollster::block_on(diff::file_diff(
            &open.repo,
            open.marker_style,
            from.as_deref(),
            &to,
            &file_path,
            source_path.as_deref(),
            force,
        ))
    })
    .await
}

#[tauri::command]
async fn file_text(
    path: String,
    commit_id: String,
    file_path: String,
    repos: State<'_, OpenRepos>,
) -> Result<diff::FileText, String> {
    let open = open_repo(&path, &repos).await?;
    blocking(move || {
        pollster::block_on(diff::file_text(
            &open.repo,
            open.marker_style,
            &commit_id,
            &file_path,
        ))
    })
    .await
}

#[tauri::command]
async fn conflict_hunks(
    path: String,
    commit_id: String,
    file_path: String,
    repos: State<'_, OpenRepos>,
) -> Result<conflict::ConflictFile, String> {
    let open = open_repo(&path, &repos).await?;
    blocking(move || pollster::block_on(conflict::conflict_hunks(&open.repo, &commit_id, &file_path)))
        .await
}

#[tauri::command]
async fn tree_files(
    path: String,
    commit_id: String,
    repos: State<'_, OpenRepos>,
) -> Result<Vec<diff::TreeEntry>, String> {
    let open = open_repo(&path, &repos).await?;
    blocking(move || pollster::block_on(diff::tree_files(&open.repo, &commit_id))).await
}

#[tauri::command]
async fn head_op_id(path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        repo::head_op_id(&PathBuf::from(path)).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Runs a jj CLI command in the workspace containing `path`.
async fn jj_in(
    path: String,
    build: impl FnOnce() -> anyhow::Result<Vec<String>> + Send + 'static,
) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        let args = build()?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        jj_cli::run(&root, &args)
    })
    .await
}

/// Runs several jj commands in order, stopping at the first failure, and
/// reports them as one result.
async fn jj_in_many(
    path: String,
    build: impl FnOnce() -> anyhow::Result<Vec<Vec<String>>> + Send + 'static,
) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        let mut combined = jj_cli::CommandOutput::empty();
        for args in build()? {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if !combined.append(jj_cli::run(&root, &args)?) {
                break;
            }
        }
        Ok(combined)
    })
    .await
}

/// Opens an http(s) URL (a remote's web page) in the default browser.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.chars().any(char::is_whitespace) {
        return Err(format!("not a web URL: {url}"));
    }
    std::process::Command::new("open")
        .arg(&url)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn workspace_root(path: &str) -> anyhow::Result<PathBuf> {
    repo::find_workspace_root(&PathBuf::from(path)).ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))
}

/// Local commits that already landed on a remote as other commits.
#[tauri::command]
async fn landed_leftovers(path: String) -> Result<Vec<landed::Leftover>, String> {
    blocking(move || landed::find(&workspace_root(&path)?)).await
}

/// Replaces local commits that already landed on a remote with their copies,
/// finding them again so nothing acts on a stale list.
#[tauri::command]
async fn jj_replace_landed(path: String) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = workspace_root(&path)?;
        let leftovers = landed::find(&root)?;
        let mut combined = jj_cli::CommandOutput::empty();
        if leftovers.is_empty() {
            combined.stdout = "No local commits have landed on a remote.".to_owned();
            return Ok(combined);
        }
        for args in landed::replace_commands(&root, &leftovers)? {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if !combined.append(jj_cli::run(&root, &args)?) {
                break;
            }
        }
        Ok(combined)
    })
    .await
}

/// Terminal apps that open a window in a folder handed to them, by app name.
const TERMINALS: &[&str] = &["Terminal", "Ghostty", "iTerm"];

/// The terminal apps in `TERMINALS` that are installed, in that order.
#[tauri::command]
fn installed_terminals() -> Vec<String> {
    let mut dirs = vec![
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Utilities"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join("Applications"));
    }
    TERMINALS
        .iter()
        .filter(|name| dirs.iter().any(|dir| dir.join(format!("{name}.app")).exists()))
        .map(|name| (*name).to_owned())
        .collect()
}

/// Opens a repo's folder in Finder, or in one of `TERMINALS`.
#[tauri::command]
fn open_folder(path: String, app: Option<String>) -> Result<(), String> {
    if !std::path::Path::new(&path).is_dir() {
        return Err(format!("not a folder: {path}"));
    }
    let mut command = std::process::Command::new("open");
    match app.as_deref() {
        None => {}
        Some(app) if TERMINALS.contains(&app) => {
            command.args(["-a", app]);
        }
        Some(other) => return Err(format!("can't open folders in {other}")),
    }
    command.arg(&path).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
async fn jj_bookmark_create(
    path: String,
    name: String,
    revision: String,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_revision(&revision)?;
        Ok(jj_cli::strings(&["bookmark", "create", &name, "-r", &revision]))
    })
    .await
}

#[tauri::command]
async fn jj_bookmark_set(
    path: String,
    name: String,
    revision: String,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_revision(&revision)?;
        Ok(jj_cli::strings(&[
            "bookmark",
            "set",
            &name,
            "-r",
            &revision,
            "--allow-backwards",
        ]))
    })
    .await
}

#[tauri::command]
async fn jj_bookmark_delete(path: String, name: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        Ok(jj_cli::strings(&["bookmark", "delete", &name]))
    })
    .await
}

#[tauri::command]
async fn jj_bookmark_track(
    path: String,
    name: String,
    remote: String,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_ref_name(&remote)?;
        // `name@remote` is deprecated in 0.40 in favour of --remote.
        Ok(jj_cli::strings(&["bookmark", "track", &name, &format!("--remote={remote}")]))
    })
    .await
}

/// Stops syncing a local bookmark with a remote one (nothing is deleted).
#[tauri::command]
async fn jj_bookmark_untrack(
    path: String,
    name: String,
    remote: String,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_ref_name(&remote)?;
        Ok(jj_cli::strings(&["bookmark", "untrack", &name, &format!("--remote={remote}")]))
    })
    .await
}

#[tauri::command]
async fn jj_tag_create(
    path: String,
    name: String,
    revision: String,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_revision(&revision)?;
        Ok(jj_cli::strings(&["tag", "set", &name, "-r", &revision]))
    })
    .await
}

#[tauri::command]
async fn jj_tag_delete(path: String, name: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        // Names are globs by default.
        Ok(jj_cli::strings(&["tag", "delete", &format!("exact:{name}")]))
    })
    .await
}

/// jj can't push tags yet, so export them to its git repo (which a
/// non-colocated repo only does on demand) and push with git.
#[tauri::command]
async fn jj_push_tag(
    path: String,
    name: String,
    remote: String,
) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_ref_name(&remote)?;
        if name.contains(':') || name.starts_with('+') {
            anyhow::bail!("not a valid tag name: {name}");
        }
        let mut combined = jj_cli::CommandOutput::empty();
        if !combined.append(jj_cli::run(&root, &["git", "export"])?) {
            return Ok(combined);
        }
        let git_root = jj_cli::run(&root, &["git", "root"])?;
        if !git_root.success {
            combined.append(git_root);
            return Ok(combined);
        }
        let git_dir = PathBuf::from(git_root.stdout.trim());
        let refspec = format!("refs/tags/{name}:refs/tags/{name}");
        if combined.append(jj_cli::run_git(&root, &git_dir, &["push", &remote, &refspec])?) {
            // Fetch it back so jj records that the remote has it.
            let tag = format!("--tag=exact:{name}");
            combined.append(jj_cli::run(&root, &["git", "fetch", &format!("--remote={remote}"), &tag])?);
        }
        Ok(combined)
    })
    .await
}

/// Deletes a tag from a remote with git, then fetches its tags: only a
/// pattern fetch drops jj's record of the remote's tag (and the local one
/// following it), not a plain or exact-name one.
#[tauri::command]
async fn jj_delete_remote_tag(
    path: String,
    name: String,
    remote: String,
) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_ref_name(&remote)?;
        if name.contains(':') || name.starts_with('+') {
            anyhow::bail!("not a valid tag name: {name}");
        }
        let mut combined = jj_cli::CommandOutput::empty();
        let git_root = jj_cli::run(&root, &["git", "root"])?;
        if !git_root.success {
            combined.append(git_root);
            return Ok(combined);
        }
        let git_dir = PathBuf::from(git_root.stdout.trim());
        let refspec = format!(":refs/tags/{name}");
        if combined.append(jj_cli::run_git(&root, &git_dir, &["push", &remote, &refspec])?) {
            combined.append(jj_cli::run(&root, &["git", "fetch", &format!("--remote={remote}"), "--tag=*"])?);
        }
        Ok(combined)
    })
    .await
}

/// Publishes a bookmark the remote doesn't have yet: track it, then push.
#[tauri::command]
async fn jj_push_new_bookmark(
    path: String,
    name: String,
    remote: String,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in_many(path, move || {
        jj_cli::validate_ref_name(&name)?;
        jj_cli::validate_ref_name(&remote)?;
        Ok(vec![
            jj_cli::strings(&["bookmark", "track", &name, &format!("--remote={remote}")]),
            jj_cli::strings(&["git", "push", "--bookmark", &name, &format!("--remote={remote}")]),
        ])
    })
    .await
}

/// Fetches, then fetches every tag: a plain fetch only brings tags on the
/// history it fetched, and `--tag` on its own skips the branches.
#[tauri::command]
async fn jj_git_fetch(
    path: String,
    remote: Option<String>,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in_many(path, move || {
        let mut fetch = jj_cli::strings(&["git", "fetch"]);
        if let Some(remote) = remote {
            jj_cli::validate_ref_name(&remote)?;
            fetch.push(format!("--remote={remote}"));
        }
        let mut tags = fetch.clone();
        tags.push("--tag=*".to_owned());
        Ok(vec![fetch, tags])
    })
    .await
}

#[tauri::command]
async fn jj_remote_add(path: String, name: String, url: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::remote_add_args(&name, &url)).await
}

/// Renames a remote, changes its URL, or both.
#[tauri::command]
async fn jj_remote_edit(
    path: String,
    name: String,
    new_name: Option<String>,
    url: Option<String>,
) -> Result<jj_cli::CommandOutput, String> {
    let both = new_name.is_some() && url.is_some();
    let mut out =
        jj_in_many(path, move || jj_cli::remote_edit_args(&name, new_name.as_deref(), url.as_deref())).await?;
    // They're separate commands, so say if only the first went through.
    if both && !out.success && out.command.contains(" && ") {
        out.stderr += "\nThe remote was renamed, but its URL wasn't changed.";
    }
    Ok(out)
}

/// Removes a remote and jj's record of its bookmarks.
#[tauri::command]
async fn jj_remote_remove(path: String, name: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        Ok(jj_cli::strings(&["git", "remote", "remove", &name]))
    })
    .await
}

/// Snapshots the working copy, so edits made outside jj become an operation
/// that the head op id shows.
#[tauri::command]
async fn jj_snapshot(path: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, || Ok(jj_cli::strings(&["util", "snapshot"]))).await
}

/// Imports refs changed outside jj, such as by the git CLI.
#[tauri::command]
async fn jj_git_import(path: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, || Ok(jj_cli::strings(&["git", "import"]))).await
}

#[tauri::command]
async fn jj_git_push(
    path: String,
    bookmark: Option<String>,
    remote: Option<String>,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let mut args = jj_cli::strings(&["git", "push"]);
        if let Some(name) = bookmark {
            jj_cli::validate_ref_name(&name)?;
            args.extend(jj_cli::strings(&["-b", &name]));
        }
        if let Some(remote) = remote {
            jj_cli::validate_ref_name(&remote)?;
            args.push(format!("--remote={remote}"));
        }
        Ok(args)
    })
    .await
}

#[tauri::command]
async fn jj_rebase(
    path: String,
    revisions: Vec<String>,
    mode: String,
    target: String,
    placement: String,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let args = jj_cli::rebase_args(&revisions, &mode, &target, &placement)?;
        Ok(jj_cli::ignoring_immutable(ignore_immutable, args))
    })
    .await
}

#[tauri::command]
async fn jj_set_parents(
    path: String,
    revision: String,
    parents: Vec<String>,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let args = jj_cli::set_parents_args(&revision, &parents)?;
        Ok(jj_cli::ignoring_immutable(ignore_immutable, args))
    })
    .await
}

#[tauri::command]
async fn jj_undo(path: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, || Ok(jj_cli::strings(&["undo"]))).await
}

#[tauri::command]
async fn jj_redo(path: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, || Ok(jj_cli::strings(&["redo"]))).await
}

#[tauri::command]
async fn jj_new(path: String, parents: Vec<String>) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::revisions_args("new", &parents)).await
}

#[tauri::command]
async fn jj_edit(path: String, revision: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::edit_args(&revision)).await
}

#[tauri::command]
async fn jj_abandon(
    path: String,
    revisions: Vec<String>,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let args = jj_cli::revisions_args("abandon", &revisions)?;
        Ok(jj_cli::ignoring_immutable(ignore_immutable, args))
    })
    .await
}

#[tauri::command]
async fn jj_commit(
    path: String,
    message: String,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        Ok(jj_cli::ignoring_immutable(ignore_immutable, jj_cli::commit_args(&message)))
    })
    .await
}

#[tauri::command]
async fn jj_describe(
    path: String,
    revision: String,
    message: String,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let args = jj_cli::describe_args(&revision, &message)?;
        Ok(jj_cli::ignoring_immutable(ignore_immutable, args))
    })
    .await
}

#[tauri::command]
async fn jj_duplicate(
    path: String,
    revisions: Vec<String>,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::revisions_args("duplicate", &revisions)).await
}

/// Cherry-pick: copy commits onto, after or before another.
#[tauri::command]
async fn jj_duplicate_to(
    path: String,
    revisions: Vec<String>,
    target: String,
    placement: String,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let args = jj_cli::placed_args("duplicate", &revisions, &target, &placement)?;
        Ok(jj_cli::ignoring_immutable(ignore_immutable, args))
    })
    .await
}

/// A new commit undoing others' changes, placed onto, after or before a commit.
#[tauri::command]
async fn jj_revert(
    path: String,
    revisions: Vec<String>,
    target: String,
    placement: String,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let args = jj_cli::placed_args("revert", &revisions, &target, &placement)?;
        Ok(jj_cli::ignoring_immutable(ignore_immutable, args))
    })
    .await
}

#[tauri::command]
async fn jj_absorb(path: String, revision: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::absorb_args(&revision)).await
}

#[tauri::command]
async fn jj_squash(
    path: String,
    revisions: Vec<String>,
    into: String,
    paths: Vec<String>,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        let args = jj_cli::squash_args(&revisions, &into, &paths)?;
        Ok(jj_cli::ignoring_immutable(ignore_immutable, args))
    })
    .await
}

/// Runs a command line typed by the user (`:`), so their aliases work too.
#[tauri::command]
async fn jj_exec(
    path: String,
    line: String,
    change_id: Option<String>,
    commit_id: Option<String>,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::exec_args(&line, change_id.as_deref(), commit_id.as_deref())).await
}

/// Adds a workspace at `destination` (relative to the repo's folder), or
/// beside the repo's folder when none is given.
#[tauri::command]
async fn jj_workspace_add(
    path: String,
    name: String,
    destination: Option<String>,
    revision: Option<String>,
) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        let destination = match destination {
            Some(d) => root.join(d),
            None => jj_cli::default_workspace_dir(&root, &name)?,
        };
        let args = jj_cli::workspace_add_args(&name, &destination, revision.as_deref())?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        jj_cli::run(&root, &args)
    })
    .await
}

/// Stops tracking a workspace; its folder is left alone.
#[tauri::command]
async fn jj_workspace_forget(path: String, name: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || {
        jj_cli::validate_ref_name(&name)?;
        Ok(jj_cli::strings(&["workspace", "forget", "--", &name]))
    })
    .await
}

/// Forgets a workspace and moves its folder to the Trash.
#[tauri::command]
async fn jj_workspace_delete(path: String, name: String) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        jj_cli::delete_workspace(&root, &name)
    })
    .await
}

#[tauri::command]
async fn op_log(path: String, limit: Option<usize>) -> Result<Vec<repo::OpEntry>, String> {
    blocking(move || repo::op_log(&PathBuf::from(path), limit.unwrap_or(200))).await
}

#[tauri::command]
async fn op_changes(path: String, op_id: String) -> Result<repo::OpChanges, String> {
    blocking(move || repo::op_changes(&PathBuf::from(path), &op_id)).await
}

#[tauri::command]
async fn jj_op_restore(path: String, op_id: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::op_args("restore", &op_id)).await
}

#[tauri::command]
async fn jj_op_revert(path: String, op_id: String) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::op_args("revert", &op_id)).await
}

/// Splits `revision` into two commits; the first gets the changes selected in
/// `plan`. jj runs this very binary as its diff editor (see `split_tool`).
/// `jj split --message` only describes the first commit, so a
/// `second_message` is a describe of the remainder afterwards: two operations.
#[tauri::command]
async fn jj_split(
    path: String,
    revision: String,
    plan: split_tool::SplitPlan,
    message: Option<String>,
    second_message: Option<String>,
    ignore_immutable: bool,
) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        // The first commit keeps the change id, which finds the remainder afterwards.
        let change_id = match &second_message {
            Some(_) => {
                let args = jj_cli::change_id_args(&revision)?;
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let out = jj_cli::run(&root, &args)?;
                if !out.success {
                    return Ok(out);
                }
                Some(out.stdout.trim().to_owned())
            }
            None => None,
        };
        let program = std::env::current_exe()?;
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let plan_path = std::env::temp_dir().join(format!(
            "jig-split-plan-{}-{}.json",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let (configs, args) =
            jj_cli::split_args(&revision, message.as_deref(), &program, &plan_path)?;
        std::fs::write(&plan_path, serde_json::to_vec(&plan)?)?;
        let args = jj_cli::ignoring_immutable(ignore_immutable, args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = jj_cli::run_with_config(&root, &configs, &args);
        let _ = std::fs::remove_file(&plan_path);
        let mut combined = jj_cli::CommandOutput::empty();
        if !combined.append(result?) {
            return Ok(combined);
        }
        if let (Some(change_id), Some(second)) = (change_id, second_message) {
            let args = jj_cli::describe_split_remainder_args(&change_id, &second)?;
            let args = jj_cli::ignoring_immutable(ignore_immutable, args);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            combined.append(jj_cli::run(&root, &args)?);
        }
        Ok(combined)
    })
    .await
}

/// Resolves `file_path` in `revision` to `content`. jj runs this very binary as
/// its merge tool (see `resolve_tool`), which copies the content into place.
#[tauri::command]
async fn jj_resolve(
    path: String,
    revision: String,
    file_path: String,
    content: String,
) -> Result<jj_cli::CommandOutput, String> {
    blocking(move || {
        let root = repo::find_workspace_root(&PathBuf::from(&path))
            .ok_or_else(|| anyhow::anyhow!("{path} is not inside a jj repository"))?;
        let program = std::env::current_exe()?;
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let content_path = std::env::temp_dir().join(format!(
            "jig-resolve-content-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let (configs, args) =
            jj_cli::resolve_args(&revision, &file_path, &program, &content_path)?;
        std::fs::write(&content_path, content.as_bytes())?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = jj_cli::run_with_config(&root, &configs, &args);
        let _ = std::fs::remove_file(&content_path);
        result
    })
    .await
}

/// Resolves `file_path` in `revision` by taking one whole side.
#[tauri::command]
async fn jj_resolve_side(
    path: String,
    revision: String,
    file_path: String,
    side: String,
) -> Result<jj_cli::CommandOutput, String> {
    jj_in(path, move || jj_cli::resolve_side_args(&revision, &file_path, &side)).await
}

#[derive(serde::Serialize)]
struct InitialRepo {
    path: String,
    /// Given on the command line or in `JIG_REPO`, rather than the current
    /// directory, so it wins over the last-opened repo.
    explicit: bool,
}

/// The repo to open at startup, if any.
#[tauri::command]
fn initial_repo(opened: State<'_, OpenedRepo>) -> Option<InitialRepo> {
    if let Some(path) = opened.0.lock().unwrap().take() {
        return Some(InitialRepo { path, explicit: true });
    }
    let explicit = std::env::args()
        .skip(1)
        .find(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("JIG_REPO").map(PathBuf::from));
    let (candidate, is_explicit) = match explicit {
        Some(path) => (path, true),
        None => (std::env::current_dir().ok()?, false),
    };
    let candidate = std::fs::canonicalize(candidate).ok()?;
    repo::find_workspace_root(&candidate).map(|p| InitialRepo {
        path: p.display().to_string(),
        explicit: is_explicit,
    })
}

/// The workspace a folder opened from Finder or `open -a` belongs to; the
/// folder itself when it isn't in one, so the tab shows why it can't load.
fn opened_repo_path(url: &tauri::Url) -> Option<String> {
    let path = std::fs::canonicalize(url.to_file_path().ok()?).ok()?;
    let root = repo::find_workspace_root(&path).unwrap_or(path);
    Some(root.display().to_string())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(OpenRepos::default())
        .manage(OpenedRepo::default())
        .manage(windows::WindowOrder::default())
        .manage(windows::WindowInits::default())
        .on_window_event(windows::on_window_event)
        .menu(menu::build)
        .on_menu_event(menu::on_event)
        .setup(|_app| {
            #[cfg(target_os = "macos")]
            menu::set_dock_menu();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_log,
            commit_diff,
            compare_diff,
            jj_duplicate_to,
            jj_revert,
            file_diff,
            file_text,
            conflict_hunks,
            tree_files,
            head_op_id,
            initial_repo,
            jj_bookmark_create,
            jj_bookmark_set,
            jj_bookmark_delete,
            jj_bookmark_track,
            jj_bookmark_untrack,
            jj_push_new_bookmark,
            jj_tag_create,
            jj_tag_delete,
            jj_push_tag,
            jj_delete_remote_tag,
            jj_git_fetch,
            jj_git_import,
            jj_remote_add,
            jj_remote_edit,
            jj_remote_remove,
            jj_snapshot,
            open_url,
            open_folder,
            installed_terminals,
            landed_leftovers,
            jj_replace_landed,
            jj_git_push,
            jj_rebase,
            jj_set_parents,
            jj_undo,
            jj_redo,
            jj_new,
            jj_edit,
            jj_abandon,
            jj_describe,
            jj_commit,
            jj_duplicate,
            jj_absorb,
            jj_squash,
            jj_split,
            jj_resolve,
            jj_resolve_side,
            op_log,
            op_changes,
            jj_op_restore,
            jj_op_revert,
            jj_exec,
            jj_workspace_add,
            jj_workspace_forget,
            jj_workspace_delete,
            windows::open_window,
            windows::take_window_init,
            windows::window_at
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = event {
                use tauri::{Emitter, Manager};
                for path in urls.iter().filter_map(opened_repo_path) {
                    // At launch nothing is listening yet, so `initial_repo`
                    // picks it up; once running, the event opens the tab in
                    // the frontmost window.
                    *app.state::<OpenedRepo>().0.lock().unwrap() = Some(path.clone());
                    let _ = match app.state::<windows::WindowOrder>().frontmost() {
                        Some(label) => app.emit_to(label, "open-repo", path),
                        None => app.emit("open-repo", path),
                    };
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}
