use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use grep_regex::RegexMatcher;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, MmapChoice, SearcherBuilder};
use ignore::{WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const ANDROID_SHARED_STORAGE_PREFIX: &str = "/storage/emulated/0";
const FUSE_MAX_THREADS: usize = 2;

/// Errors returned by [`SearchService::search`].
#[derive(Debug, Error)]
pub enum SearchError {
    #[error("search root does not exist: {0}")]
    InvalidRoot(PathBuf),

    #[error("invalid regex pattern: {0}")]
    InvalidPattern(#[from] grep_regex::Error),

    #[error("search failed: {0}")]
    Io(#[from] std::io::Error),
}

/// A single line match returned by [`SearchService::search`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatch {
    pub path: PathBuf,
    pub line_number: u64,
    pub line_text: String,
}

impl SearchMatch {
    /// Serializes the match into a JSON value for MCP/tool responses.
    pub fn to_json(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

/// Ripgrep-backed search service tuned for Android storage and 32-bit address spaces.
pub struct SearchService;

impl SearchService {
    /// Returns the walker thread count for `root`, capping to 2 on Android FUSE storage.
    pub fn thread_count_for_root(root: &Path) -> usize {
        if root
            .to_string_lossy()
            .starts_with(ANDROID_SHARED_STORAGE_PREFIX)
        {
            FUSE_MAX_THREADS
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get().min(8))
                .unwrap_or(4)
        }
    }

    fn build_searcher() -> grep_searcher::Searcher {
        let mut builder = SearcherBuilder::new();
        builder
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true);

        #[cfg(target_pointer_width = "32")]
        {
            // Avoid exhausting 32-bit virtual address space on armv7.
            builder.memory_map(MmapChoice::never());
        }

        #[cfg(not(target_pointer_width = "32"))]
        {
            // SAFETY: files are only read-only searched within a local workspace.
            builder.memory_map(unsafe { MmapChoice::auto() });
        }

        builder.build()
    }

    /// Searches files under `root` for lines matching regex `pattern`, returning at most `max_results`.
    pub fn search(
        root: impl AsRef<Path>,
        pattern: &str,
        max_results: usize,
    ) -> Result<Vec<SearchMatch>, SearchError> {
        let root = root.as_ref();
        if !root.exists() {
            return Err(SearchError::InvalidRoot(root.to_path_buf()));
        }
        if max_results == 0 {
            return Ok(Vec::new());
        }

        let matcher = RegexMatcher::new(pattern)?;
        let threads = Self::thread_count_for_root(root);

        let results: Arc<Mutex<Vec<SearchMatch>>> = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));

        let walker = WalkBuilder::new(root).threads(threads).build_parallel();

        walker.run(|| {
            let matcher = matcher.clone();
            let results = Arc::clone(&results);
            let count = Arc::clone(&count);
            let mut searcher = Self::build_searcher();

            Box::new(move |entry| {
                if count.load(Ordering::Relaxed) >= max_results {
                    return WalkState::Quit;
                }

                let Ok(entry) = entry else {
                    return WalkState::Continue;
                };

                let is_file = entry
                    .file_type()
                    .map(|ft| ft.is_file())
                    .unwrap_or(false);
                if !is_file {
                    return WalkState::Continue;
                }

                let path = entry.path().to_path_buf();
                let mut local_matches = Vec::new();

                let _ = searcher.search_path(
                    &matcher,
                    &path,
                    UTF8(|line_num, line| {
                        local_matches.push(SearchMatch {
                            path: path.clone(),
                            line_number: line_num,
                            line_text: line.trim_end_matches(&['\r', '\n'][..]).to_string(),
                        });
                        if count.load(Ordering::Relaxed) + local_matches.len() >= max_results {
                            Ok(false)
                        } else {
                            Ok(true)
                        }
                    }),
                );

                if !local_matches.is_empty() {
                    let mut guard = results.lock().expect("search results mutex poisoned");
                    for m in local_matches {
                        if guard.len() >= max_results {
                            break;
                        }
                        guard.push(m);
                        count.fetch_add(1, Ordering::Relaxed);
                    }
                    if guard.len() >= max_results {
                        return WalkState::Quit;
                    }
                }

                WalkState::Continue
            })
        });

        let mut final_results = Arc::try_unwrap(results)
            .map(|m| m.into_inner().expect("search results mutex poisoned"))
            .unwrap_or_else(|arc| arc.lock().expect("search results mutex poisoned").clone());

        final_results.sort_by(|a, b| a.path.cmp(&b.path).then(a.line_number.cmp(&b.line_number)));
        final_results.truncate(max_results);
        Ok(final_results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tools_search_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn searches_files_and_respects_max_results() {
        let dir = make_temp_dir("basic");
        fs::write(dir.join("a.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
        fs::write(dir.join("b.rs"), "fn alpha_two() {}\nlet x = 1;\n").unwrap();

        let all = SearchService::search(&dir, r"fn alpha", 10).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].line_number, 1);
        assert!(all[0].line_text.contains("alpha"));

        let capped = SearchService::search(&dir, r"fn alpha", 1).unwrap();
        assert_eq!(capped.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_gitignored_files() {
        let dir = make_temp_dir("gitignore");
        fs::create_dir(dir.join(".git")).unwrap();
        fs::write(dir.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(dir.join("ignored.txt"), "needle\n").unwrap();
        fs::write(dir.join("kept.txt"), "needle\n").unwrap();

        let matches = SearchService::search(&dir, "needle", 10).unwrap();
        assert_eq!(matches.len(), 1);
        assert!(matches[0].path.ends_with("kept.txt"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn caps_threads_on_android_fuse_storage() {
        let fuse_path = Path::new("/storage/emulated/0/Documents/project");
        assert_eq!(SearchService::thread_count_for_root(fuse_path), 2);
    }

    #[test]
    fn returns_error_for_missing_root_and_bad_regex() {
        let missing = Path::new("/nonexistent_tools_search_root_98765");
        let err = SearchService::search(missing, "foo", 10).unwrap_err();
        assert!(matches!(err, SearchError::InvalidRoot(_)));

        let dir = make_temp_dir("bad_regex");
        let err = SearchService::search(&dir, "[unclosed", 10).unwrap_err();
        assert!(matches!(err, SearchError::InvalidPattern(_)));
        let _ = fs::remove_dir_all(&dir);
    }
}
