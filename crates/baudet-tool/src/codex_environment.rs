use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Default)]
pub(crate) struct CodexEnvironment {
    pub read_paths: Vec<PathBuf>,
    bin_paths: Vec<PathBuf>,
    rustup_home: Option<PathBuf>,
    java_home: Option<PathBuf>,
    developer_dir: Option<PathBuf>,
}

impl CodexEnvironment {
    pub fn discover(deadline: Instant, cancelled: &dyn Fn() -> bool) -> Self {
        let mut environment = Self::default();
        for path in ["/usr/local", "/opt"] {
            let path = Path::new(path);
            environment.allow_read(path);
            environment.add_bin(&path.join("bin"));
        }
        environment.add_bin(Path::new("/opt/homebrew/bin"));

        let java = std::env::var_os("JAVA_HOME").map(PathBuf::from).or_else(|| default_java_home(deadline, cancelled));
        environment.java_home = java.filter(|path| path.is_absolute() && path.join("bin/java").is_file());
        for path in environment
            .java_home
            .clone()
            .into_iter()
            .chain(["MAVEN_HOME", "M2_HOME"].into_iter().filter_map(std::env::var_os).map(PathBuf::from))
        {
            if path.is_absolute() && path.parent().is_some() && path.join("bin").is_dir() {
                environment.allow_read(&path);
                environment.add_bin(&path.join("bin"));
            }
        }

        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|path| path.is_absolute()) {
            environment.add_bin(&home.join(".cargo/bin"));
            let rustup = home.join(".rustup");
            if rustup.join("toolchains").is_dir() {
                environment.allow_read(&rustup.join("toolchains"));
                environment.allow_read(&rustup.join("settings.toml"));
                environment.rustup_home = Some(rustup);
            }
            for tool in ["java", "maven"] {
                let current = home.join(".sdkman/candidates").join(tool).join("current");
                if let Ok(installation) = current.canonicalize() {
                    if installation.join("bin").is_dir() {
                        environment.allow_read(&installation);
                        environment.add_bin(&installation.join("bin"));
                        if tool == "java" && environment.java_home.is_none() {
                            environment.java_home = Some(installation);
                        }
                    }
                }
            }
        }

        // Apple keeps the compiler, `xcrun` and the SDKs under one developer folder, and the
        // `xcrun` shim loads its frameworks from the surrounding app folder. Reading them is all
        // a build needs. Silent absence is fine: without a toolchain there is nothing to allow.
        if let Some(dir) = discover_developer_dir(deadline, cancelled) {
            environment.allow_read(&dir);
            for tools in ["Frameworks", "SharedFrameworks"] {
                if let Some(support) = dir.parent().map(|contents| contents.join(tools)) {
                    environment.allow_read(&support);
                }
            }
            environment.developer_dir = Some(dir);
        }

        if let Ok(entries) = std::fs::read_dir("/opt") {
            for entry in entries.flatten() {
                let bin = entry.path().join("bin");
                if bin.join("mvn").is_file() {
                    environment.add_bin(&bin);
                }
            }
        }
        if let Some(path) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&path) {
                if directory
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| matches!(name, "bin" | "sbin" | "shims"))
                {
                    environment.add_bin(&directory);
                }
            }
        }
        environment
    }

    pub fn allow_read(&mut self, path: &Path) {
        if path.is_absolute() && path.parent().is_some() && path.exists() {
            if let Ok(canonical) = path.canonicalize() {
                if canonical.parent().is_some() {
                    for directory in [canonical, path.to_owned()] {
                        if !self.read_paths.contains(&directory) {
                            self.read_paths.push(directory);
                        }
                    }
                }
            }
        }
    }

    fn add_bin(&mut self, path: &Path) {
        if path.is_absolute() && path.is_dir() {
            // Keep the lookup path and grant its resolved installation path.
            if !self.bin_paths.iter().any(|entry| entry == path) {
                self.bin_paths.push(path.to_owned());
            }
            self.allow_read(path);
        }
    }

    pub fn configure(&self, command: &mut Command, home: &Path) {
        let path = std::env::join_paths(
            self.bin_paths
                .iter()
                .map(|path| path.as_os_str())
                .chain(["/usr/bin", "/bin"].into_iter().map(std::ffi::OsStr::new)),
        );
        if let Ok(path) = path {
            command.env("PATH", path);
        }
        if let Some(home) = &self.rustup_home {
            command.env("RUSTUP_HOME", home);
        }
        if let Some(home) = &self.java_home {
            command.env("JAVA_HOME", home);
        }
        if let Some(dir) = &self.developer_dir {
            command.env("DEVELOPER_DIR", dir);
        }
        command.env("MAVEN_USER_HOME", home.join(".m2"));
        let mut maven_opts = OsString::from("-Duser.home=");
        maven_opts.push(home);
        command.env("MAVEN_OPTS", maven_opts);
    }
}

#[cfg(target_os = "macos")]
fn default_java_home(deadline: Instant, cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    probe_path(&["/usr/libexec/java_home"], deadline, cancelled)
}

#[cfg(target_os = "macos")]
fn probe_path(argv: &[&str], deadline: Instant, cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    let budget = deadline.saturating_duration_since(Instant::now()).min(std::time::Duration::from_secs(2));
    if budget.is_zero() || cancelled() {
        return None;
    }
    let outcome =
        crate::process_runner::ProcessRunner::run_cancellable(argv, Path::new("/"), budget, |_| {}, cancelled).ok()?;
    (outcome.exit_code == Some(0)).then(|| PathBuf::from(outcome.stdout.text.trim()))
}

#[cfg(not(target_os = "macos"))]
fn default_java_home(_deadline: Instant, _cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    None
}

/// The developer folder reported by `$DEVELOPER_DIR` or `xcode-select`, when one is installed.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn developer_dir() -> Option<PathBuf> {
    discover_developer_dir(Instant::now() + std::time::Duration::from_secs(2), &|| false)
}

#[cfg(target_os = "macos")]
fn discover_developer_dir(deadline: Instant, cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    let discovered = std::env::var_os("DEVELOPER_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .or_else(|| probe_path(&["/usr/bin/xcode-select", "-p"], deadline, cancelled))?;
    discovered.is_dir().then_some(discovered)
}

#[cfg(not(target_os = "macos"))]
fn discover_developer_dir(_deadline: Instant, _cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    None
}
