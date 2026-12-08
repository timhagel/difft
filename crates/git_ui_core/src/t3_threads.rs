//! Optional T3 Code harness adapter: read-only access to its thread database.
//!
//! T3 keeps orchestration state in `~/.t3/userdata/statev2.sqlite`. This module
//! opens it read-only and treats failures as "no data" so Difft can fall back
//! to a configured `review_export.command` or the generic worktree picker.

use anyhow::Result;
use collections::HashMap;
use project::git_store::Repository;
use sqlez::connection::Connection;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

const T3_DATABASE_RELATIVE_PATH: &str = ".t3/userdata/statev2.sqlite";
const MAX_THREADS_PER_PROJECT: usize = 40;

pub fn default_database_path() -> PathBuf {
    util::paths::home_dir().join(T3_DATABASE_RELATIVE_PATH)
}

/// The repository a worktree belongs to, as an external tool should see it.
#[derive(Clone, Debug, PartialEq)]
pub struct RepoRoots {
    /// The main checkout. Equals `worktree_root` outside of linked worktrees.
    pub repo_root: PathBuf,
    /// The directory the reviewed files live in.
    pub worktree_root: PathBuf,
    pub is_linked_worktree: bool,
}

impl RepoRoots {
    pub fn from_repository(repository: &Repository) -> Self {
        let worktree_root = repository.work_directory_abs_path.to_path_buf();
        let is_linked_worktree = repository.repository_dir_abs_path
            != repository.common_dir_abs_path
            || is_under_t3_worktrees(&worktree_root);
        let repo_root = if is_linked_worktree
            && repository.common_dir_abs_path.file_name() == Some(OsStr::new(".git"))
        {
            repository
                .common_dir_abs_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| worktree_root.clone())
        } else {
            worktree_root.clone()
        };
        Self {
            repo_root,
            worktree_root,
            is_linked_worktree,
        }
    }
}

fn is_under_t3_worktrees(path: &Path) -> bool {
    path.starts_with(util::paths::home_dir().join(".t3/worktrees"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct T3Thread {
    pub thread_id: String,
    pub title: String,
}

pub fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        path.to_string()
    } else {
        trimmed.to_string()
    }
}

const WORKTREE_THREAD_SQL: &str = "
    SELECT t.thread_id, COALESCE(t.title, '')
    FROM orchestration_v2_projection_threads AS t
    WHERE t.deleted_at IS NULL
      AND t.archived_at IS NULL
      AND json_valid(t.payload_json)
      AND COALESCE(json_extract(t.payload_json, '$.lineage.relationshipToParent'), '') <> 'subagent'
      AND rtrim(json_extract(t.payload_json, '$.worktreePath'), '/') = ?1
    ORDER BY t.updated_at DESC
    LIMIT 1";

const PROJECT_THREAD_SQL: &str = "
    SELECT t.thread_id, COALESCE(t.title, '')
    FROM orchestration_v2_projection_threads AS t
    JOIN projection_projects AS p ON p.project_id = t.project_id
    WHERE p.deleted_at IS NULL
      AND rtrim(p.workspace_root, '/') = ?1
      AND t.deleted_at IS NULL
      AND t.archived_at IS NULL
      AND json_valid(t.payload_json)
      AND COALESCE(json_extract(t.payload_json, '$.lineage.relationshipToParent'), '') <> 'subagent'
      AND json_extract(t.payload_json, '$.worktreePath') IS NULL
    ORDER BY t.updated_at DESC
    LIMIT 1";

/// Finds the thread assigned to `roots`: one bound to exactly this worktree,
/// otherwise (for a normal checkout only) the project's newest unassigned
/// thread. A missing database is not an error.
pub fn lookup_thread(database_path: &Path, roots: &RepoRoots) -> Result<Option<T3Thread>> {
    if !database_path.exists() {
        return Ok(None);
    }
    let connection = Connection::open_readonly(&database_path.to_string_lossy())?;

    let query = |sql: &str, path: &Path| -> Result<Option<T3Thread>> {
        let normalized = normalize_path(&path.to_string_lossy());
        let rows = connection.select_bound::<String, (String, String)>(sql)?(normalized)?;
        Ok(rows
            .into_iter()
            .next()
            .map(|(thread_id, title)| T3Thread { thread_id, title }))
    };

    if let Some(thread) = query(WORKTREE_THREAD_SQL, &roots.worktree_root)? {
        return Ok(Some(thread));
    }
    if roots.is_linked_worktree {
        return Ok(None);
    }
    query(PROJECT_THREAD_SQL, &roots.repo_root)
}

#[derive(Clone, Debug, PartialEq)]
pub struct T3Project {
    pub title: String,
    pub workspace_root: PathBuf,
    /// Newest first.
    pub threads: Vec<T3ThreadEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct T3ThreadEntry {
    pub thread_id: String,
    pub title: String,
    /// The thread's worktree, or the project's checkout when it has none.
    pub path: PathBuf,
    pub branch: Option<String>,
    pub has_worktree: bool,
}

const PROJECTS_SQL: &str = "
    SELECT p.project_id, COALESCE(p.title, ''), rtrim(p.workspace_root, '/')
    FROM projection_projects AS p
    WHERE p.deleted_at IS NULL AND p.archived_at IS NULL
    ORDER BY p.updated_at DESC";

const THREADS_SQL: &str = "
    SELECT t.project_id,
           t.thread_id,
           COALESCE(t.title, ''),
           COALESCE(rtrim(json_extract(t.payload_json, '$.worktreePath'), '/'), ''),
           COALESCE(json_extract(t.payload_json, '$.branch'), '')
    FROM orchestration_v2_projection_threads AS t
    WHERE t.deleted_at IS NULL
      AND t.archived_at IS NULL
      AND json_valid(t.payload_json)
      AND COALESCE(json_extract(t.payload_json, '$.lineage.relationshipToParent'), '') != 'subagent'
    ORDER BY t.updated_at DESC";

/// Loads every live project with its live, non-subagent threads, dropping
/// threads whose worktree no longer exists on disk.
pub fn load_projects(database_path: &Path) -> Result<Vec<T3Project>> {
    if !database_path.exists() {
        return Ok(Vec::new());
    }
    let connection = Connection::open_readonly(&database_path.to_string_lossy())?;

    let projects = connection.select::<(String, String, String)>(PROJECTS_SQL)?()?;
    let threads = connection.select::<(String, String, String, String, String)>(THREADS_SQL)?()?;

    let mut threads_by_project: HashMap<String, Vec<T3ThreadEntry>> = HashMap::default();
    for (project_id, thread_id, title, worktree_path, branch) in threads {
        let has_worktree = !worktree_path.is_empty();
        let entries = threads_by_project.entry(project_id).or_default();
        if entries.len() >= MAX_THREADS_PER_PROJECT {
            continue;
        }
        entries.push(T3ThreadEntry {
            thread_id,
            title,
            path: PathBuf::from(worktree_path),
            branch: Some(branch).filter(|branch| !branch.is_empty()),
            has_worktree,
        });
    }

    Ok(projects
        .into_iter()
        .map(|(project_id, title, workspace_root)| {
            let workspace_root = PathBuf::from(workspace_root);
            let threads = threads_by_project
                .remove(&project_id)
                .unwrap_or_default()
                .into_iter()
                .map(|mut thread| {
                    if !thread.has_worktree {
                        thread.path = workspace_root.clone();
                    }
                    thread
                })
                .filter(|thread| thread.path.exists())
                .collect();
            T3Project {
                title,
                workspace_root,
                threads,
            }
        })
        .filter(|project| project.workspace_root.exists())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn roots(worktree: &str, is_linked_worktree: bool) -> RepoRoots {
        RepoRoots {
            repo_root: PathBuf::from("/repo"),
            worktree_root: PathBuf::from(worktree),
            is_linked_worktree,
        }
    }

    fn create_t3_database(path: &Path, project_root: &Path, worktree: &Path) {
        let connection = Connection::open_file(&path.to_string_lossy());
        let project_root = project_root.to_string_lossy();
        let worktree = worktree.to_string_lossy();
        for statement in [
            "CREATE TABLE projection_projects (
                project_id TEXT, title TEXT, workspace_root TEXT, updated_at TEXT,
                deleted_at TEXT, archived_at TEXT
            )"
            .to_string(),
            "CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT, project_id TEXT, title TEXT, payload_json TEXT,
                updated_at TEXT, archived_at TEXT, deleted_at TEXT
            )"
            .to_string(),
            format!(
                "INSERT INTO projection_projects VALUES
                    ('p1', 'Repo', '{project_root}/', '2026-01-01', NULL, NULL),
                    ('p2', 'Gone', '/definitely/not/here', '2026-01-02', NULL, NULL),
                    ('p3', 'Deleted', '{project_root}', '2026-01-03', '2026-01-04', NULL)"
            ),
            format!(
                r#"INSERT INTO orchestration_v2_projection_threads VALUES
                ('root-old', 'p1', 'Old root', '{{"worktreePath":null}}', '2026-01-01', NULL, NULL),
                ('root-new', 'p1', 'New root', '{{"worktreePath":null,"branch":"main"}}', '2026-02-01', NULL, NULL),
                ('root-archived', 'p1', 'Archived', '{{"worktreePath":null}}', '2026-03-01', '2026-03-02', NULL),
                ('sub', 'p1', 'Subagent', '{{"worktreePath":null,"lineage":{{"relationshipToParent":"subagent"}}}}', '2026-03-05', NULL, NULL),
                ('missing-tree', 'p1', 'Removed tree', '{{"worktreePath":"/definitely/not/here/tree"}}', '2026-01-20', NULL, NULL),
                ('tree', 'p1', 'Tree thread', '{{"worktreePath":"{worktree}/","branch":"feature/x"}}', '2026-01-15', NULL, NULL)"#
            ),
        ] {
            connection.exec(&statement).unwrap()().unwrap();
        }
    }

    #[test]
    fn test_lookup_matches_worktree_then_project() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("statev2.sqlite");
        create_t3_database(&database_path, Path::new("/repo"), Path::new("/work/tree"));

        let worktree = lookup_thread(&database_path, &roots("/work/tree", true))
            .unwrap()
            .unwrap();
        assert_eq!(worktree.thread_id, "tree");
        assert_eq!(worktree.title, "Tree thread");

        let root = lookup_thread(&database_path, &roots("/repo", false))
            .unwrap()
            .unwrap();
        assert_eq!(root.thread_id, "root-new");

        assert_eq!(
            lookup_thread(&database_path, &roots("/work/other", true)).unwrap(),
            None
        );
    }

    #[test]
    fn test_lookup_is_read_only_and_tolerates_missing_database() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.sqlite");
        assert_eq!(
            lookup_thread(&missing, &roots("/repo", false)).unwrap(),
            None
        );
        assert!(!missing.exists());

        let database_path = directory.path().join("statev2.sqlite");
        create_t3_database(&database_path, Path::new("/repo"), Path::new("/work/tree"));
        let connection = Connection::open_readonly(&database_path.to_string_lossy()).unwrap();
        assert!(
            connection
                .exec("DELETE FROM orchestration_v2_projection_threads")
                .and_then(|mut run| run())
                .is_err()
        );
    }

    #[test]
    fn test_load_projects_groups_live_threads_under_existing_projects() {
        let directory = tempfile::tempdir().unwrap();
        let project_root = directory.path().join("repo");
        let worktree = directory.path().join("worktrees").join("tree");
        std::fs::create_dir_all(&project_root).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        let database_path = directory.path().join("statev2.sqlite");
        create_t3_database(&database_path, &project_root, &worktree);

        let projects = load_projects(&database_path).unwrap();
        assert_eq!(projects.len(), 1);
        let project = projects
            .iter()
            .find(|project| project.title == "Repo")
            .unwrap();
        assert_eq!(project.workspace_root, project_root);

        let titles = project
            .threads
            .iter()
            .map(|thread| thread.title.as_str())
            .collect::<Vec<_>>();
        assert_eq!(titles, ["New root", "Tree thread", "Old root"]);

        let tree = &project.threads[1];
        assert_eq!(tree.path, worktree);
        assert!(tree.has_worktree);
        assert_eq!(tree.branch.as_deref(), Some("feature/x"));
        assert_eq!(project.threads[0].path, project_root);
        assert_eq!(project.threads[0].branch.as_deref(), Some("main"));
    }
}
