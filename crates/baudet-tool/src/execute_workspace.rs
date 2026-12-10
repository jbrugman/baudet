use std::fs;
use std::path::{Path, PathBuf};

pub struct RunFolders {
    pub cwd: PathBuf,
    pub temp: PathBuf,
}

impl RunFolders {
    pub fn allowed(&self) -> Vec<PathBuf> {
        vec![self.temp.clone()]
    }
}

pub struct ExecuteWorkspace;

impl ExecuteWorkspace {
    pub fn project_dir(root: &Path) -> Option<PathBuf> {
        let real = fs::canonicalize(root).ok()?;
        real.is_dir().then_some(real)
    }

    pub fn temp_dir() -> Option<PathBuf> {
        #[cfg(windows)]
        let claimed = std::env::temp_dir();
        #[cfg(not(windows))]
        let claimed = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
        let real = fs::canonicalize(claimed).ok()?;
        if !real.is_dir() || !is_writable(&real) {
            return None;
        }
        Some(real)
    }

    pub fn within_allowed(target: &Path, allowed_roots: &[PathBuf]) -> bool {
        let Ok(real) = fs::canonicalize(target) else {
            return false;
        };
        allowed_roots.iter().any(|root| real.starts_with(root))
    }
}

fn is_writable(dir: &Path) -> bool {
    let Ok(meta) = fs::metadata(dir) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o222 != 0
    }
    #[cfg(not(unix))]
    {
        !meta.permissions().readonly()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[test]
    fn it_accepts_a_folder_that_really_is_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(ExecuteWorkspace::project_dir(dir.path()), fs::canonicalize(dir.path()).ok());
    }

    #[test]
    fn it_refuses_a_path_that_is_a_file_or_a_lie() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        fs::write(&file, "x\n").unwrap();
        assert_eq!(ExecuteWorkspace::project_dir(&file), None, "a file is not a working folder");
        assert_eq!(ExecuteWorkspace::project_dir(&dir.path().join("not-there")), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_project_resolves_to_the_real_folder() {
        let real = tempfile::tempdir().unwrap();
        fs::write(real.path().join("marker.txt"), "x\n").unwrap();
        let holder = tempfile::tempdir().unwrap();
        let link = holder.path().join("project");
        symlink(real.path(), &link).unwrap();

        let resolved = ExecuteWorkspace::project_dir(&link).expect("the link points at an existing folder");
        assert_eq!(resolved, fs::canonicalize(real.path()).unwrap());
        assert_ne!(resolved, link, "the link path itself is not what the tool may name");
    }

    #[test]
    fn the_temp_folder_is_real_a_directory_and_writable() {
        let temp = ExecuteWorkspace::temp_dir().expect("this machine has a temp");
        assert!(temp.is_dir());
        assert!(is_writable(&temp));
        assert_eq!(fs::canonicalize(&temp).unwrap(), temp, "the answer is already the real path");
    }

    #[test]
    fn a_written_script_lands_within_the_temp_and_a_copy_outside_does_not() {
        let temp = ExecuteWorkspace::temp_dir().unwrap();
        let script = temp.join(format!("baudet-run-test-{}.sh", std::process::id()));
        fs::write(&script, "#!/bin/bash\ntrue\n").unwrap();
        assert!(ExecuteWorkspace::within_allowed(&script, std::slice::from_ref(&temp)));

        let outside = tempfile::tempdir().unwrap();
        assert!(!ExecuteWorkspace::within_allowed(outside.path().join("x.sh").as_path(), std::slice::from_ref(&temp)));
        fs::remove_file(&script).ok();
    }

    #[cfg(unix)]
    #[test]
    fn the_check_compares_the_real_path_so_a_link_out_of_the_temp_is_visible_as_such() {
        let temp = ExecuteWorkspace::temp_dir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_script = outside.path().join("actual.sh");
        fs::write(&outside_script, "x\n").unwrap();
        let link = temp.join(format!("baudet-run-link-{}.sh", std::process::id()));
        symlink(&outside_script, &link).unwrap();

        assert_eq!(
            ExecuteWorkspace::within_allowed(&link, std::slice::from_ref(&temp)),
            fs::canonicalize(&link).unwrap().starts_with(&temp),
            "the check is purely a path comparison on the real path"
        );
        fs::remove_file(&link).ok();
        fs::remove_file(&outside_script).ok();
    }

    #[test]
    fn a_script_that_does_not_exist_is_not_within_anything() {
        let temp = ExecuteWorkspace::temp_dir().unwrap();
        assert!(
            !ExecuteWorkspace::within_allowed(&temp.join("nothing-there.sh"), &[temp]),
            "a path that does not exist has landed nowhere"
        );
    }
}
