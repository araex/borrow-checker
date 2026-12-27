//! Backend on `gix` for the Git library spike.

use std::collections::BTreeMap;
use std::path::Path;

use spike_common::*;

pub struct Backend;

impl Backend {
    pub fn new() -> Self {
        Backend
    }
}

fn error(context: &str, cause: impl std::fmt::Display) -> SpikeError {
    SpikeError(format!("{context}: {cause}"))
}

fn open(repo: &Path) -> Result<gix::Repository> {
    gix::open(repo).map_err(|e| error(&format!("could not open {}", repo.display()), e))
}

fn object_id(oid: &Oid) -> Result<gix::ObjectId> {
    oid.parse()
        .map_err(|e| error(&format!("invalid object ID {oid}"), e))
}

fn full_name(name: &str) -> Result<gix::refs::FullName> {
    gix::refs::FullName::try_from(name)
        .map_err(|e| error(&format!("invalid reference name {name}"), e))
}

fn signature() -> gix::actor::SignatureRef<'static> {
    gix::actor::SignatureRef {
        name: "borrow-checker spike".into(),
        email: "spike@example.invalid".into(),
        time: "1700000000 +0000",
    }
}

fn is_ref_constraint_error(e: &gix::Error) -> bool {
    use gix::refs::file::transaction::prepare::{MustNotExist, ReferenceOutOfDate};

    e.downcast_any_ref::<MustNotExist>().is_some()
        || e.downcast_any_ref::<ReferenceOutOfDate>().is_some()
        || e.is_not_found()
}

fn apply_ref_edit(
    repo: &gix::Repository,
    edit: gix::refs::transaction::RefEdit,
    create_only: bool,
) -> Result<RefUpdate> {
    match repo.edit_references_as(std::iter::once(edit), Some(signature())) {
        Ok(edits) => {
            // gix treats MustNotExist as success when the existing target already
            // equals the new target. The returned edit records that a value existed,
            // so preserve the stricter create-only contract without a pre-read.
            let existed = create_only
                && edits.iter().any(|edit| match &edit.change {
                    gix::refs::transaction::Change::Update { expected, .. } => !matches!(
                        expected,
                        gix::refs::transaction::PreviousValue::MustNotExist
                    ),
                    gix::refs::transaction::Change::Delete { .. } => false,
                });
            Ok(if existed {
                RefUpdate::NotAtExpected
            } else {
                RefUpdate::Done
            })
        }
        Err(e) if is_ref_constraint_error(&e) => Ok(RefUpdate::NotAtExpected),
        Err(e) => Err(error("conditional reference edit failed", e)),
    }
}

fn sync_path(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            sync_path(&entry?.path())?;
        }
        std::fs::File::open(path)?.sync_all()?;
    } else if metadata.is_file() {
        std::fs::File::open(path)?.sync_all()?;
    }
    Ok(())
}

fn ssh_not_possible(operation: &str) -> SpikeError {
    SpikeError(format!(
        "{operation} is not supported by this backend on gix 0.91.0, and no connection was attempted. Its stock blocking SSH transport starts an external `ssh` program and offers this backend no in-process host key callback and no way to pass private key bytes. gix-protocol 0.69.0 has no code to push"
    ))
}

impl spike_common::Backend for Backend {
    fn name(&self) -> &'static str {
        "gix"
    }

    fn init_bare(&self, repo: &Path) -> Result<()> {
        gix::init_bare(repo).map(|_| ()).map_err(|e| {
            error(
                &format!("could not initialize bare repository {}", repo.display()),
                e,
            )
        })
    }

    fn commit(
        &self,
        repo: &Path,
        parents: &[&Oid],
        remove: &[&str],
        files: &BTreeMap<String, Vec<u8>>,
        message: &str,
    ) -> Result<Oid> {
        let repo = open(repo)?;
        let parents = parents
            .iter()
            .map(|oid| object_id(oid))
            .collect::<Result<Vec<_>>>()?;
        let base = match parents.first() {
            Some(parent) => repo
                .find_commit(*parent)
                .and_then(|commit| commit.tree_id())
                .map_err(|e| error("could not read the first parent's tree", e))?
                .detach(),
            None => gix::ObjectId::empty_tree(repo.object_hash()),
        };
        let mut editor = repo
            .edit_tree(base)
            .map_err(|e| error("could not open the base tree for editing", e))?;
        for path in remove {
            editor
                .remove(*path)
                .map_err(|e| error(&format!("could not remove {path} from the tree"), e))?;
        }
        for (path, bytes) in files {
            let blob = repo
                .write_blob(bytes)
                .map_err(|e| error(&format!("could not write blob for {path}"), e))?;
            editor
                .upsert(
                    path.as_str(),
                    gix::objs::tree::EntryKind::Blob,
                    blob.detach(),
                )
                .map_err(|e| error(&format!("could not add {path} to the tree"), e))?;
        }
        let tree = editor
            .write()
            .map_err(|e| error("could not write the edited tree", e))?
            .detach();
        let tree = if tree == gix::ObjectId::empty_tree(repo.object_hash()) {
            // The empty tree is virtual in gix. Write it explicitly so the commit
            // never refers to an object absent from the object database.
            repo.write_object(gix::objs::Tree::empty())
                .map_err(|e| error("could not write the empty tree", e))?
                .detach()
        } else {
            tree
        };
        let commit = repo
            .new_commit_as(signature(), signature(), message, tree, parents)
            .map_err(|e| error("could not write the commit", e))?;
        Ok(commit.id.to_string())
    }

    fn read_ref(&self, repo: &Path, name: &str) -> Result<Option<Oid>> {
        let repo = open(repo)?;
        let Some(mut reference) = repo
            .try_find_reference(name)
            .map_err(|e| error(&format!("could not read reference {name}"), e))?
        else {
            return Ok(None);
        };
        reference
            .follow_to_object()
            .map(|id| Some(id.detach().to_string()))
            .map_err(|e| error(&format!("could not resolve reference {name}"), e))
    }

    fn set_ref(
        &self,
        repo: &Path,
        name: &str,
        new: &Oid,
        expected: Option<&Oid>,
    ) -> Result<RefUpdate> {
        use gix::refs::transaction::{PreviousValue, RefEdit};
        use gix::refs::Target;

        let repo = open(repo)?;
        let new = object_id(new)?;
        let create_only = expected.is_none();
        let expected = match expected {
            Some(oid) => PreviousValue::MustExistAndMatch(Target::Object(object_id(oid)?)),
            None => PreviousValue::MustNotExist,
        };
        let edit = RefEdit::update(full_name(name)?, new, expected, "spike: conditional update");
        apply_ref_edit(&repo, edit, create_only)
    }

    fn delete_ref(&self, repo: &Path, name: &str, expected: &Oid) -> Result<RefUpdate> {
        use gix::refs::transaction::{PreviousValue, RefEdit};
        use gix::refs::Target;

        let repo = open(repo)?;
        let expected = PreviousValue::MustExistAndMatch(Target::Object(object_id(expected)?));
        let edit = RefEdit::delete(full_name(name)?, expected);
        apply_ref_edit(&repo, edit, false)
    }

    fn set_config(&self, repo: &Path, key: &str, value: Option<&str>) -> Result<()> {
        let repo = open(repo)?;
        let path = repo
            .config_path(gix::config::Source::Local)
            .map_err(|e| error("could not locate the repository config", e))?;
        let mut transaction = repo
            .config_file_mut(path)
            .map_err(|e| error("could not lock the repository config", e))?;
        let parsed = gix::config::KeyRef::parse_unvalidated(gix::bstr::BStr::new(key))
            .ok_or_else(|| SpikeError(format!("invalid config key {key}")))?;
        match value {
            Some(value) => {
                transaction
                    .set_raw_value(key, value)
                    .map_err(|e| error(&format!("could not set config key {key}"), e))?;
            }
            None => {
                let ids = transaction
                    .sections_and_ids_by_name(parsed.section_name)
                    .into_iter()
                    .flatten()
                    .filter_map(|(section, id)| {
                        (section.header().subsection_name() == parsed.subsection_name).then_some(id)
                    })
                    .collect::<Vec<_>>();
                for id in ids {
                    if let Some(mut section) = transaction.section_mut_by_id(id) {
                        while section.remove(parsed.value_name).is_some() {}
                    }
                }
            }
        }
        transaction
            .commit()
            .map_err(|e| error("could not commit the repository config", e))
    }

    fn sync(&self, repo: &Path, _step: SyncStep) -> Result<SyncMechanism> {
        sync_path(repo)?;
        Ok(SyncMechanism::AdapterSync)
    }

    fn observe(&self, _ssh: &Ssh) -> Result<Vec<(String, Option<Oid>)>> {
        Err(ssh_not_possible("observe"))
    }

    fn fetch_counts(
        &self,
        _repo: &Path,
        _ssh: &Ssh,
        _branch: &str,
        _baseline: Option<&Oid>,
    ) -> Result<FetchCounts> {
        Err(ssh_not_possible("fetch_counts"))
    }

    fn push(
        &self,
        _repo: &Path,
        _ssh: &Ssh,
        _oid: &Oid,
        _branch: &str,
        _expected: Option<&Oid>,
    ) -> Result<PushOutcome> {
        Err(ssh_not_possible("push"))
    }

    fn key_path(&self) -> &'static str {
        "Not supported by this backend on gix 0.91.0: the stock blocking SSH transport runs an external `ssh` program (gix_transport SpawnProcessOnDemand), which takes credentials from its own configuration, files or agent. The transport interface has no way to pass private key bytes from memory. This backend made no connection. It did not write a key file and did not use an agent. A different transport could be supplied to gix; that was not tried."
    }

    fn config_isolation(&self) -> &'static str {
        "No connection is attempted by the unsupported network methods. gix 0.91.0 provides Repository::remote_at_without_url_rewrite() to suppress url.<base>.insteadOf and pushInsteadOf, but the SSH and push limitations above prevent using it in this backend."
    }

    fn conditional_update_api(&self) -> &'static str {
        "Repository::edit_references_as() with RefEdit::{update,delete} and PreviousValue::MustNotExist or PreviousValue::MustExistAndMatch(Target::Object(...)); the comparison happens while the ref transaction holds its lock."
    }

    fn push_classification(&self) -> &'static str {
        "Not supported by this backend on gix 0.91.0: gix-protocol 0.69.0 has no code for a push, so this backend sends no update and classifies nothing. This backend made no connection."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spike_common::Backend as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    type TestResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    /// An exclusively allocated test directory, removed when dropped. The
    /// guard owns only the directory tempfile allocated; pre-existing data in
    /// the shared temporary directory is never touched.
    struct TestDir {
        path: PathBuf,
        _guard: tempfile::TempDir,
    }

    impl TestDir {
        fn new() -> TestResult<Self> {
            let guard = tempfile::TempDir::new()?;
            let path = guard.path().to_path_buf();
            Ok(Self {
                path,
                _guard: guard,
            })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    fn git_output(repo: &Path, args: &[&str]) -> std::io::Result<Output> {
        Command::new("git")
            .arg("--git-dir")
            .arg(repo)
            .args(args)
            .output()
    }

    fn git_stdout(repo: &Path, args: &[&str]) -> TestResult<String> {
        let output = git_output(repo, args)?;
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout)?;
        println!(
            "git --git-dir {} {} → {}",
            repo.display(),
            args.join(" "),
            stdout.trim_end()
        );
        Ok(stdout)
    }

    fn synced(backend: &Backend, repo: &Path, step: SyncStep) -> TestResult<()> {
        let mechanism = backend.sync(repo, step)?;
        assert_eq!(mechanism, SyncMechanism::AdapterSync);
        println!("sync {step:?} → {mechanism:?}");
        Ok(())
    }

    #[test]
    fn local_operations_match_git_cli() -> TestResult<()> {
        let temp = TestDir::new()?;
        let repo = temp.path();
        let backend = Backend::new();
        backend.init_bare(repo)?;

        let root_files = BTreeMap::from([
            ("README".to_string(), b"root\n".to_vec()),
            (
                "events/expense.created/00000000-0000-4000-8000-000000000001.json".to_string(),
                b"{\"id\":1}\n".to_vec(),
            ),
            ("events/obsolete.json".to_string(), b"remove me\n".to_vec()),
        ]);
        let root = backend.commit(repo, &[], &[], &root_files, "root")?;
        println!("root commit → {root}");
        let raw = git_stdout(repo, &["cat-file", "-p", &root])?;
        assert!(
            raw.contains("author borrow-checker spike <spike@example.invalid> 1700000000 +0000")
        );
        assert!(
            raw.contains("committer borrow-checker spike <spike@example.invalid> 1700000000 +0000")
        );

        let second_files = BTreeMap::from([(
            "events/expense.created/00000000-0000-4000-8000-000000000001.json".to_string(),
            b"{\"id\":2}\n".to_vec(),
        )]);
        let second = backend.commit(
            repo,
            &[&root],
            &["events/obsolete.json"],
            &second_files,
            "second",
        )?;
        let side_files = BTreeMap::from([("side.txt".to_string(), b"side\n".to_vec())]);
        let side = backend.commit(repo, &[&root], &[], &side_files, "side")?;
        let merge_files = BTreeMap::from([
            ("side.txt".to_string(), b"side\n".to_vec()),
            ("merge.txt".to_string(), b"merge\n".to_vec()),
        ]);
        let merge = backend.commit(repo, &[&second, &side], &[], &merge_files, "merge")?;
        println!("second commit → {second}\nside commit → {side}\nmerge commit → {merge}");

        assert_eq!(
            git_stdout(repo, &["log", "--format=%P", "-1", &second])?.trim(),
            root
        );
        assert_eq!(
            git_stdout(repo, &["log", "--format=%P", "-1", &merge])?.trim(),
            format!("{second} {side}")
        );
        let paths = git_stdout(repo, &["ls-tree", "-r", "--name-only", &merge])?;
        assert!(paths.contains("events/expense.created/00000000-0000-4000-8000-000000000001.json"));
        assert!(paths.contains("side.txt"));
        assert!(!paths.contains("events/obsolete.json"));
        let nested = git_stdout(
            repo,
            &[
                "cat-file",
                "-p",
                &format!(
                    "{merge}:events/expense.created/00000000-0000-4000-8000-000000000001.json"
                ),
            ],
        )?;
        assert_eq!(nested, "{\"id\":2}\n");
        synced(&backend, repo, SyncStep::Objects)?;

        let config_key = "borrowchecker.integrate.pending";
        backend.set_config(repo, config_key, Some("x y z"))?;
        assert_eq!(
            git_stdout(repo, &["config", "--get", config_key])?,
            "x y z\n"
        );
        synced(&backend, repo, SyncStep::ConfigSet)?;

        assert_eq!(backend.read_ref(repo, LOCAL_REF)?, None);
        assert_eq!(
            backend.set_ref(repo, LOCAL_REF, &root, None)?,
            RefUpdate::Done
        );
        assert_eq!(backend.read_ref(repo, LOCAL_REF)?, Some(root.clone()));
        synced(&backend, repo, SyncStep::RefSet)?;
        let refs = git_stdout(repo, &["for-each-ref", "--format=%(refname) %(objectname)"])?;
        assert!(refs.contains(&format!("{LOCAL_REF} {root}")));

        let second_ref = "refs/borrow-checker/remote";
        assert_eq!(
            backend.set_ref(repo, second_ref, &root, None)?,
            RefUpdate::Done
        );
        synced(&backend, repo, SyncStep::RefSetSecond)?;

        assert_eq!(
            backend.set_ref(repo, LOCAL_REF, &second, None)?,
            RefUpdate::NotAtExpected
        );
        assert_eq!(
            backend.set_ref(repo, LOCAL_REF, &root, None)?,
            RefUpdate::NotAtExpected
        );
        assert_eq!(backend.read_ref(repo, LOCAL_REF)?, Some(root.clone()));
        assert_eq!(
            backend.set_ref(repo, LOCAL_REF, &second, Some(&root))?,
            RefUpdate::Done
        );
        assert_eq!(
            backend.set_ref(repo, LOCAL_REF, &root, Some(&root))?,
            RefUpdate::NotAtExpected
        );
        assert_eq!(backend.read_ref(repo, LOCAL_REF)?, Some(second.clone()));
        assert_eq!(
            backend.delete_ref(repo, LOCAL_REF, &root)?,
            RefUpdate::NotAtExpected
        );
        assert_eq!(backend.read_ref(repo, LOCAL_REF)?, Some(second.clone()));

        assert_eq!(
            backend.delete_ref(repo, second_ref, &root)?,
            RefUpdate::Done
        );
        assert_eq!(backend.read_ref(repo, second_ref)?, None);
        assert_eq!(
            backend.delete_ref(repo, second_ref, &root)?,
            RefUpdate::NotAtExpected
        );
        synced(&backend, repo, SyncStep::RefDelete)?;
        assert_eq!(
            backend.delete_ref(repo, LOCAL_REF, &second)?,
            RefUpdate::Done
        );
        assert_eq!(backend.read_ref(repo, LOCAL_REF)?, None);
        assert_eq!(
            backend.set_ref(repo, LOCAL_REF, &root, None)?,
            RefUpdate::Done
        );

        let url_key = "url.ssh://example.invalid/decoy.insteadOf";
        let bound = "ssh://example.invalid/bound";
        backend.set_config(repo, url_key, Some(bound))?;
        assert_eq!(
            git_stdout(repo, &["config", "--get", url_key])?,
            format!("{bound}\n")
        );
        backend.set_config(repo, url_key, None)?;
        assert_eq!(
            git_output(repo, &["config", "--get", url_key])?
                .status
                .code(),
            Some(1)
        );

        backend.set_config(repo, config_key, None)?;
        synced(&backend, repo, SyncStep::ConfigRemove)?;
        assert_eq!(
            git_output(repo, &["config", "--get", config_key])?
                .status
                .code(),
            Some(1)
        );
        let refs = git_stdout(repo, &["for-each-ref", "--format=%(refname) %(objectname)"])?;
        assert!(refs.contains(&format!("{LOCAL_REF} {root}")));
        assert!(!refs.contains(second_ref));

        let free = free_bytes(repo)?;
        assert!(free > 0);
        println!("free_bytes({}) → {free}", repo.display());
        Ok(())
    }
}
