use std::path::{Path, PathBuf};
use std::process::Stdio;

use gix::bstr::ByteSlice;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::process::Command;

const ANDROID_SHARED_STORAGE_PREFIX: &str = "/storage/emulated/0";

/// Errors returned by [`GitService`].
#[derive(Debug, Error)]
pub enum GitError {
    #[error("repository path does not exist: {0}")]
    InvalidRepo(PathBuf),

    #[error("failed to open git repository: {0}")]
    Open(String),

    #[error("git operation failed: {0}")]
    Operation(String),

    #[error("fallback git binary failed: {0}")]
    FallbackIo(#[from] std::io::Error),
}

/// Status kind for a file in the working tree or index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    TypeChange,
    Conflict,
}

/// A single entry from [`GitService::status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEntry {
    pub path: String,
    pub kind: StatusKind,
    pub staged: bool,
}

/// Repository status summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatus {
    pub branch: String,
    pub entries: Vec<StatusEntry>,
}

impl GitStatus {
    /// Serializes the status summary into a JSON value for MCP/tool responses.
    pub fn to_json(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

/// A single file diff from [`GitService::diff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffEntry {
    pub path: String,
    pub kind: StatusKind,
    pub staged: bool,
    pub patch: String,
}

/// Commit metadata returned by [`GitService::log`] and [`GitService::commit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitInfo {
    pub id: String,
    pub short_id: String,
    pub summary: String,
    pub author: String,
    pub timestamp_secs: i64,
}

/// Output from [`GitService::run_fallback_git`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackGitOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Pure-Rust `gix` service with Bionic `git` ELF fallback for complex operations.
pub struct GitService;

impl GitService {
    /// Builds `gix::open::Options` with 32-bit `armv7` pack/mmap limits and Android FUSE overrides.
    pub fn open_options(repo_path: &Path) -> gix::open::Options {
        let mut overrides: Vec<String> = Vec::new();

        #[cfg(target_pointer_width = "32")]
        {
            // Keep packfile windows and mmap usage bounded on 32-bit armv7 address spaces.
            overrides.push("core.packedGitWindowSize=16m".to_string());
            overrides.push("core.packedGitLimit=64m".to_string());
            overrides.push("pack.windowMemory=32m".to_string());
        }

        if repo_path
            .to_string_lossy()
            .starts_with(ANDROID_SHARED_STORAGE_PREFIX)
        {
            overrides.push("core.fileMode=false".to_string());
            overrides.push("core.symlinks=false".to_string());
        }

        gix::open::Options::default().config_overrides(overrides)
    }

    fn open_repo(repo_path: &Path) -> Result<gix::Repository, GitError> {
        if !repo_path.exists() {
            return Err(GitError::InvalidRepo(repo_path.to_path_buf()));
        }
        gix::open_opts(repo_path, Self::open_options(repo_path))
            .map_err(|e| GitError::Open(e.to_string()))
    }

    /// Returns the current branch name and working-tree / index status entries.
    pub fn status(repo_path: impl AsRef<Path>) -> Result<GitStatus, GitError> {
        let repo = Self::open_repo(repo_path.as_ref())?;

        let branch = match repo.head_name() {
            Ok(Some(name)) => name.shorten().to_str_lossy().into_owned(),
            Ok(None) => "HEAD (detached)".to_string(),
            Err(_) => "unborn".to_string(),
        };

        let platform = repo
            .status(gix::progress::Discard)
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let iter = platform
            .into_iter(Vec::<gix::bstr::BString>::new())
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let mut entries = Vec::new();
        for item_res in iter {
            let item = item_res.map_err(|e| GitError::Operation(e.to_string()))?;
            match item {
                gix::status::Item::IndexWorktree(iw) => {
                    use gix::status::index_worktree::Item as IwItem;
                    match iw {
                        IwItem::Modification { rela_path, status, .. } => {
                            use gix::status::plumbing::index_as_worktree::EntryStatus;
                            let kind = match status {
                                EntryStatus::Change(_) => StatusKind::Modified,
                                EntryStatus::NeedsUpdate(_) => StatusKind::Modified,
                                EntryStatus::IntentToAdd => StatusKind::Added,
                                EntryStatus::Conflict { .. } => StatusKind::Conflict,
                            };
                            entries.push(StatusEntry {
                                path: rela_path.to_str_lossy().into_owned(),
                                kind,
                                staged: false,
                            });
                        }
                        IwItem::DirectoryContents { entry, .. } => {
                            if matches!(
                                entry.status,
                                gix::dir::entry::Status::Untracked
                            ) {
                                entries.push(StatusEntry {
                                    path: entry.rela_path.to_str_lossy().into_owned(),
                                    kind: StatusKind::Untracked,
                                    staged: false,
                                });
                            }
                        }
                        IwItem::Rewrite {
                            dirwalk_entry,
                            ..
                        } => {
                            entries.push(StatusEntry {
                                path: dirwalk_entry.rela_path.to_str_lossy().into_owned(),
                                kind: StatusKind::Renamed,
                                staged: false,
                            });
                        }
                    }
                }
                gix::status::Item::TreeIndex(ti) => {
                    use gix::diff::index::ChangeRef;
                    let (path, kind) = match ti {
                        ChangeRef::Addition { location, .. } => (location, StatusKind::Added),
                        ChangeRef::Deletion { location, .. } => (location, StatusKind::Deleted),
                        ChangeRef::Modification { location, .. } => (location, StatusKind::Modified),
                        ChangeRef::Rewrite { location, .. } => (location, StatusKind::Renamed),
                    };
                    entries.push(StatusEntry {
                        path: path.to_str_lossy().into_owned(),
                        kind,
                        staged: true,
                    });
                }
            }
        }

        entries.sort_by(|a, b| a.path.cmp(&b.path).then(a.staged.cmp(&b.staged)));
        Ok(GitStatus { branch, entries })
    }

    /// Computes unified diffs for modified/added/deleted files in the repository.
    pub fn diff(repo_path: impl AsRef<Path>) -> Result<Vec<DiffEntry>, GitError> {
        let repo_path = repo_path.as_ref();
        let status = Self::status(repo_path)?;
        let repo = Self::open_repo(repo_path)?;
        let workdir = repo
            .workdir()
            .ok_or_else(|| GitError::Operation("bare repositories are not supported".into()))?;

        let index = repo
            .index_or_empty()
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let mut diffs = Vec::new();
        for entry in status.entries {
            let full_path = workdir.join(&entry.path);
            let new_bytes = if full_path.is_file() {
                std::fs::read(&full_path).unwrap_or_default()
            } else {
                Vec::new()
            };

            let old_bytes = if let Some(idx_entry) =
                index.entry_by_path(gix::bstr::BStr::new(entry.path.as_bytes()))
            {
                repo.find_object(idx_entry.id)
                    .map(|obj| obj.data.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            let patch = Self::unified_diff_text(&entry.path, &old_bytes, &new_bytes);
            diffs.push(DiffEntry {
                path: entry.path,
                kind: entry.kind,
                staged: entry.staged,
                patch,
            });
        }

        Ok(diffs)
    }

    fn unified_diff_text(path: &str, old: &[u8], new: &[u8]) -> String {
        let old_str = String::from_utf8_lossy(old);
        let new_str = String::from_utf8_lossy(new);

        let input = gix::diff::blob::InternedInput::new(old_str.as_ref(), new_str.as_ref());
        let diff = gix::diff::blob::diff_with_slider_heuristics(
            gix::diff::blob::Algorithm::Histogram,
            &input,
        );
        let body = gix::diff::blob::UnifiedDiff::new(
            &diff,
            &input,
            gix::diff::blob::unified_diff::ConsumeBinaryHunk::new(String::new(), "\n"),
            gix::diff::blob::unified_diff::ContextSize::symmetrical(3),
        )
        .consume()
        .unwrap_or_default();

        if body.is_empty() {
            String::new()
        } else {
            format!("--- a/{path}\n+++ b/{path}\n{body}")
        }
    }

    /// Returns up to `limit` commits reachable from `HEAD` in reverse chronological order.
    pub fn log(repo_path: impl AsRef<Path>, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let repo = Self::open_repo(repo_path.as_ref())?;
        let head_id = match repo.head_id() {
            Ok(id) => id,
            Err(_) => return Ok(Vec::new()),
        };

        let walk = head_id
            .ancestors()
            .all()
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let mut commits = Vec::new();
        for info_res in walk.take(limit) {
            let info = info_res.map_err(|e| GitError::Operation(e.to_string()))?;
            let commit = repo
                .find_commit(info.id)
                .map_err(|e| GitError::Operation(e.to_string()))?;
            let decoded = commit
                .decode()
                .map_err(|e| GitError::Operation(e.to_string()))?;
            let author_sig = commit
                .author()
                .map_err(|e| GitError::Operation(e.to_string()))?;
            let committer_sig = commit
                .committer()
                .map_err(|e| GitError::Operation(e.to_string()))?;

            let id_hex = info.id.to_string();
            let short_id = id_hex.chars().take(7).collect();
            let summary = decoded
                .message()
                .summary()
                .to_str_lossy()
                .into_owned();
            let author = format!(
                "{} <{}>",
                author_sig.name.to_str_lossy(),
                author_sig.email.to_str_lossy()
            );
            let timestamp_secs = committer_sig.seconds();

            commits.push(CommitInfo {
                id: id_hex,
                short_id,
                summary,
                author,
                timestamp_secs,
            });
        }

        Ok(commits)
    }

    /// Stages all tracked/untracked worktree files? No: commits the current index as a new commit on `HEAD`.
    pub fn commit(repo_path: impl AsRef<Path>, message: &str) -> Result<CommitInfo, GitError> {
        let repo = Self::open_repo(repo_path.as_ref())?;
        let index = repo
            .index_or_empty()
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let mut tree_editor = repo
            .empty_tree()
            .edit()
            .map_err(|e| GitError::Operation(e.to_string()))?;

        for entry in index.entries() {
            let path = entry.path(&index);
            let Some(tree_mode) = entry.mode.to_tree_entry_mode() else {
                continue;
            };
            tree_editor
                .upsert(path, tree_mode.kind(), entry.id)
                .map_err(|e| GitError::Operation(e.to_string()))?;
        }

        let tree_id = tree_editor
            .write()
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let parents: Vec<gix::ObjectId> = match repo.head_id() {
            Ok(id) => vec![id.detach()],
            Err(_) => Vec::new(),
        };

        let commit_id = repo
            .commit("HEAD", message, tree_id, parents)
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let commit = repo
            .find_commit(commit_id)
            .map_err(|e| GitError::Operation(e.to_string()))?;
        let decoded = commit
            .decode()
            .map_err(|e| GitError::Operation(e.to_string()))?;
        let author_sig = commit
            .author()
            .map_err(|e| GitError::Operation(e.to_string()))?;
        let committer_sig = commit
            .committer()
            .map_err(|e| GitError::Operation(e.to_string()))?;

        let id_hex = commit_id.to_string();
        let short_id = id_hex.chars().take(7).collect();
        let summary = decoded
            .message()
            .summary()
            .to_str_lossy()
            .into_owned();
        let author = format!(
            "{} <{}>",
            author_sig.name.to_str_lossy(),
            author_sig.email.to_str_lossy()
        );

        Ok(CommitInfo {
            id: id_hex,
            short_id,
            summary,
            author,
            timestamp_secs: committer_sig.seconds(),
        })
    }

    /// Builds the argument list for the fallback `git` binary, injecting Android FUSE config flags when needed.
    pub fn build_fallback_args(repo_path: &Path, args: &[&str]) -> Vec<String> {
        let mut full_args = Vec::new();
        if repo_path
            .to_string_lossy()
            .starts_with(ANDROID_SHARED_STORAGE_PREFIX)
        {
            full_args.push("-c".to_string());
            full_args.push("core.fileMode=false".to_string());
            full_args.push("-c".to_string());
            full_args.push("core.symlinks=false".to_string());
        }
        full_args.extend(args.iter().map(|s| (*s).to_string()));
        full_args
    }

    /// Delegates complex git operations (e.g., `push`, `rebase`, `merge`) to a Bionic `git` ELF.
    pub async fn run_fallback_git(
        repo_path: impl AsRef<Path>,
        args: &[&str],
        git_bin_path: impl AsRef<Path>,
    ) -> Result<FallbackGitOutput, GitError> {
        let repo_path = repo_path.as_ref();
        if !repo_path.is_dir() {
            return Err(GitError::InvalidRepo(repo_path.to_path_buf()));
        }

        let full_args = Self::build_fallback_args(repo_path, args);
        let output = Command::new(git_bin_path.as_ref())
            .args(&full_args)
            .current_dir(repo_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;

        Ok(FallbackGitOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command as StdCommand;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_repo(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tools_git_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();

        let status = StdCommand::new("git")
            .arg("init")
            .current_dir(&dir)
            .status()
            .expect("git init should run");
        assert!(status.success());

        StdCommand::new("git")
            .args(["config", "user.name", "Agent Test"])
            .current_dir(&dir)
            .status()
            .unwrap();
        StdCommand::new("git")
            .args(["config", "user.email", "agent@example.com"])
            .current_dir(&dir)
            .status()
            .unwrap();

        dir
    }

    #[test]
    fn status_diff_commit_and_log_roundtrip() {
        let repo = make_temp_repo("roundtrip");
        let file = repo.join("hello.txt");
        fs::write(&file, "hello\nworld\n").unwrap();

        // Untracked file appears in status.
        let st = GitService::status(&repo).unwrap();
        assert!(st.entries.iter().any(|e| e.path == "hello.txt" && e.kind == StatusKind::Untracked));

        // Stage via git add, then commit via GitService::commit.
        let add_ok = StdCommand::new("git")
            .args(["add", "hello.txt"])
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(add_ok.success());

        let commit = GitService::commit(&repo, "initial commit").unwrap();
        assert_eq!(commit.summary, "initial commit");
        assert!(commit.author.contains("Agent Test"));

        // Log returns our commit.
        let log = GitService::log(&repo, 10).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].id, commit.id);

        // Modify file and check diff.
        fs::write(&file, "hello\nrust\n").unwrap();
        let diffs = GitService::diff(&repo).unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "hello.txt");
        assert!(diffs[0].patch.contains("-world"));
        assert!(diffs[0].patch.contains("+rust"));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn injects_fuse_flags_on_android_shared_storage() {
        let fuse_repo = Path::new("/storage/emulated/0/Workspaces/app");
        let args = GitService::build_fallback_args(fuse_repo, &["status", "--short"]);
        assert_eq!(
            args,
            vec![
                "-c",
                "core.fileMode=false",
                "-c",
                "core.symlinks=false",
                "status",
                "--short"
            ]
        );

        let internal_repo = Path::new("/data/data/com.example/files/workspaces/app");
        let internal_args = GitService::build_fallback_args(internal_repo, &["push"]);
        assert_eq!(internal_args, vec!["push"]);
    }

    #[tokio::test]
    async fn runs_fallback_git_command() {
        let repo = make_temp_repo("fallback");
        let out = GitService::run_fallback_git(&repo, &["rev-parse", "--is-inside-work-tree"], "git")
            .await
            .expect("fallback git should execute");

        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout.trim(), "true");

        let _ = fs::remove_dir_all(&repo);
    }
}
