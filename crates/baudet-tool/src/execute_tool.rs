use crate::execute_workspace::ExecuteWorkspace;
use crate::git_tool::GitTool;
use crate::process_runner::ProcessRunner;
use crate::safe_commands;
use crate::tool::{Tool, ToolContext, ToolResult};
use crate::{command_policy, command_signature};
use baudet_core::item::ItemKind;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Instant;

const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const MAX_TIMEOUT_SECONDS: u64 = 600;

#[derive(Debug, Default)]
pub struct ExecuteTool {
    workspace: bool,
    ask_once: bool,
    git: GitTool,
}

impl ExecuteTool {
    pub fn for_project(git: GitTool) -> Self {
        Self { workspace: true, ask_once: false, git }
    }

    pub fn for_acp() -> Self {
        Self { workspace: true, ask_once: true, git: GitTool::read_only() }
    }
}

impl Tool for ExecuteTool {
    fn name(&self) -> &str {
        "run_command"
    }

    fn item_kind(&self) -> ItemKind {
        ItemKind::CommandExecution
    }

    fn description(&self) -> &str {
        if self.workspace {
            #[cfg(windows)]
            return "Run a Windows cmd.exe command in the isolated project copy. Successful changes are written to the project. Returns stdout, stderr and the exit code.";
            #[cfg(not(windows))]
            return "Run a shell command within the project sandbox and its granted permissions. Returns stdout, stderr and the exit code.";
        }
        "Run a shell command (bash; python or other interpreters may be invoked from it) \
         with the project folder as its working directory. The command runs only \
         after the user approves it. Scripts written to the system temp folder are \
         allowed. Returns stdout, stderr and the exit code."
    }

    fn parameters(&self) -> Value {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "the shell command to run in the project folder" },
                "timeout_seconds": {
                    "type": "integer",
                    "description": "optional run timeout in seconds (default 120, max 600)"
                }
            },
            "required": ["command"]
        });
        if self.workspace && !self.ask_once && cfg!(any(target_os = "macos", target_os = "linux", windows)) {
            schema["properties"]["elevated"] = json!({
                "type": "boolean",
                "description": "Explicitly request locally installed toolchains and outbound network for this call only. Requires Codex mode and a one-time user approval. Omit for ordinary commands."
            });
        }
        schema
    }

    fn can_run_parallel(&self, args: &Value, ctx: &ToolContext) -> bool {
        ctx.exec_granted
            && !self.ask_once
            && args.get("elevated").and_then(Value::as_bool) != Some(true)
            && args.get("command").and_then(Value::as_str).is_some_and(|command| {
                ctx.auto_approve_safe
                    && safe_commands::is_safe(command)
                    && crate::git_tool::shell_git_calls(command).is_none()
                    && command_policy::forbidden_reason(command).is_none()
                    && matches!(
                        command_policy::shell_decision(command, "", ctx, self.workspace),
                        command_policy::ShellDecision::Allow
                    )
            })
    }

    fn uses_codex_mode(&self, args: &Value, ctx: &ToolContext) -> bool {
        cfg!(any(target_os = "macos", target_os = "linux", windows))
            && self.workspace
            && !self.ask_once
            && ctx.exec_granted
            && ctx.codex_mode
            && args.get("elevated").and_then(Value::as_bool) == Some(true)
            && args.get("command").and_then(Value::as_str).is_some_and(|command| {
                !command.trim().is_empty()
                    && command_policy::forbidden_reason(command).is_none()
                    && crate::git_tool::shell_git_calls(command).is_none()
            })
    }

    fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        self.execute_streaming(args, ctx, &|_| {})
    }

    fn execute_streaming(&self, args: &Value, ctx: &ToolContext, output: &dyn Fn(&str)) -> ToolResult {
        if !ctx.exec_granted {
            return fail("the project does not grant the Execute right");
        }
        let Some(command) = args.get("command").and_then(Value::as_str).filter(|text| !text.trim().is_empty()) else {
            return fail("needs a command argument");
        };
        if let Some(reason) = command_policy::forbidden_reason(command) {
            return fail(reason);
        }
        let elevated = self.uses_codex_mode(args, ctx);
        if args.get("elevated").and_then(Value::as_bool) == Some(true) && !elevated {
            return fail("extended toolchain and network access requires Codex mode and a project shell command");
        }
        if self.ask_once && crate::git_tool::shell_git_calls(command).is_some() {
            return fail("Git commands are unavailable in ACP shell mode");
        }
        if let Some(result) = self.git.execute_shell(command, ctx) {
            return result;
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        if self.workspace {
            return fail("workspace isolation is unavailable on this platform");
        }
        let Some(root) = ctx.root.as_deref() else {
            return fail("no project folder is linked to run in");
        };
        let Some(cwd) = ExecuteWorkspace::project_dir(root) else {
            return fail("the project folder is not an existing directory");
        };
        let timeout = timeout_arg(args).unwrap_or(DEFAULT_TIMEOUT_SECONDS).clamp(1, MAX_TIMEOUT_SECONDS);
        if ctx.cancelled() {
            return stopped_result();
        }
        #[cfg(windows)]
        if self.workspace && (!ctx.read_granted || !ctx.write_granted) {
            return fail("Windows project shell requires Read, Write and Execute rights");
        }

        let cwd_label = cwd.to_string_lossy();
        let pin = command_signature::workspace_pin("shell", &cwd_label, command);
        let decision = if elevated && !ctx.trust_elevated {
            command_policy::ShellDecision::Ask {
                reason: "This command requests installed toolchains and outbound network access. Project write restrictions still apply.",
                pin: None,
            }
        } else if self.ask_once {
            command_policy::ShellDecision::Ask { reason: "ACP requires approval for each shell command.", pin: None }
        } else {
            command_policy::shell_decision(command, &pin, ctx, self.workspace)
        };
        if let command_policy::ShellDecision::Ask { reason, pin } = decision {
            let allowed = if let Some(approve) = &ctx.approve_shell {
                approve(command, &cwd_label, timeout as u32, pin, reason)
            } else {
                (ctx.approve_command)(command, &cwd_label, timeout as u32, pin.unwrap_or_default())
            };
            if !allowed {
                return ToolResult::declined(format!("run_command: the user declined to run this command. {reason}"));
            }
            if ctx.cancelled() {
                return stopped_result();
            }
        }

        #[cfg(windows)]
        if self.workspace {
            let outcome = crate::windows_appcontainer::system_cmd().and_then(|exe| {
                crate::windows_appcontainer::run_project(
                    &cwd,
                    crate::windows_appcontainer::ProjectAccess { writable: true, elevated, git_workspace: false },
                    &exe,
                    &format!("cmd.exe /d /s /c \"{command}\""),
                    (timeout * 1000) as u32,
                    &ctx.cancelled,
                    output,
                )
            });
            return match outcome {
                Ok(outcome) => command_result(outcome, &cwd, timeout),
                Err(error) => fail(format!("Windows workspace sandbox: {error}")),
            };
        }

        let Some(temp) = ExecuteWorkspace::temp_dir() else {
            return fail("no writable temp folder is available to stage the run");
        };

        let private_temp = if self.workspace {
            match tempfile::Builder::new().prefix("baudet-workspace-").tempdir_in(&temp) {
                Ok(dir) => Some(dir),
                Err(_) => return fail("could not create a private workspace temp folder"),
            }
        } else {
            None
        };
        let temp = private_temp.as_ref().map_or(temp.as_path(), |dir| dir.path());
        let script = match stage_script(temp, command) {
            Ok(path) => path,
            Err(reason) => return fail(reason),
        };
        let cancelled = &ctx.cancelled;
        let outcome = if cancelled() {
            return stopped_result();
        } else if self.workspace {
            #[cfg(target_os = "linux")]
            let script_arg = script.file_name().and_then(|name| name.to_str()).map(|name| format!("/tmp/{name}"));
            #[cfg(not(target_os = "linux"))]
            let script_arg = script.to_str().map(str::to_owned);
            match script_arg {
                Some(script_arg) => run_sandboxed(
                    &["/bin/bash", &script_arg],
                    &cwd,
                    temp,
                    SandboxOptions { timeout, read: ctx.read_granted, write: ctx.write_granted, codex_mode: elevated },
                    &cancelled,
                    output,
                    |_| {},
                ),
                None => Err(command_start_error()),
            }
        } else {
            run_staged(&script, &cwd, temp, timeout, &cancelled, output)
        };
        fs::remove_file(&script).ok();
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(reason) => return fail(&reason),
        };

        command_result(outcome, &cwd, timeout)
    }
}

/// Shared with the tool loop, which recognises an interrupted turn by this text.
pub const STOPPED_OUTPUT: &str = baudet_agent::tool_loop::STOPPED_REASON;

/// The model must not read a stop as a command failure it should retry or work around.
fn stopped_result() -> ToolResult {
    ToolResult { interrupted: true, ..ToolResult::fail(STOPPED_OUTPUT) }
}

fn command_result(outcome: crate::process_runner::ProcessOutcome, cwd: &Path, timeout: u64) -> ToolResult {
    let head = match outcome.exit_code {
        Some(code) => format!("exit code: {code}"),
        None if outcome.interrupted => STOPPED_OUTPUT.to_owned(),
        None if outcome.timed_out => format!("run_command timed out after {timeout}s (no exit code)"),
        None => "run_command terminated without an exit code".to_owned(),
    };
    ToolResult {
        ok: !outcome.timed_out && !outcome.interrupted && outcome.exit_code == Some(0),
        output: head + &outcome.body(),
        exit_code: outcome.exit_code,
        interrupted: outcome.interrupted,
        timed_out: outcome.timed_out,
        duration_ms: outcome.duration_ms,
        cwd: Some(cwd.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

fn command_start_error() -> String {
    "the command could not be started or completed".into()
}

fn stage_script(temp: &Path, command: &str) -> Result<PathBuf, &'static str> {
    let path = tempfile::Builder::new()
        .prefix("baudet-run-")
        .suffix(".sh")
        .tempfile_in(temp)
        .map_err(|_| "the run script could not be staged in the temp folder")?
        .into_temp_path()
        .keep()
        .map_err(|_| "the run script could not be staged in the temp folder")?;
    if !ExecuteWorkspace::within_allowed(&path, &[temp.to_path_buf()]) {
        fs::remove_file(&path).ok();
        return Err("the run script did not stage inside the temp folder");
    }
    if fs::write(&path, format!("#!/bin/bash\n{command}\n")).is_err() {
        fs::remove_file(&path).ok();
        return Err("the run script could not be staged in the temp folder");
    }
    Ok(path)
}

fn run_staged(
    script: &Path,
    cwd: &Path,
    temp: &Path,
    timeout: u64,
    cancelled: &dyn Fn() -> bool,
    output: &dyn Fn(&str),
) -> Result<crate::process_runner::ProcessOutcome, String> {
    let script_arg = script.to_str().ok_or_else(command_start_error)?;
    let argv = ["/bin/bash", script_arg];
    if cancelled() {
        return Ok(crate::process_runner::ProcessOutcome { interrupted: true, ..Default::default() });
    }
    ProcessRunner::run_streaming(
        &argv,
        cwd,
        Duration::from_secs(timeout),
        |command| {
            command.env("TMPDIR", temp);
        },
        cancelled,
        output,
    )
    .map_err(|error| error.to_string())
}

pub(crate) struct SandboxOptions {
    pub timeout: u64,
    pub read: bool,
    pub write: bool,
    pub codex_mode: bool,
}

#[cfg(target_os = "macos")]
pub(crate) fn run_sandboxed(
    command: &[&str],
    cwd: &Path,
    temp: &Path,
    SandboxOptions { timeout, read: read_granted, write: write_granted, codex_mode }: SandboxOptions,
    cancelled: &dyn Fn() -> bool,
    output: &dyn Fn(&str),
    configure: impl FnOnce(&mut std::process::Command),
) -> Result<crate::process_runner::ProcessOutcome, String> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut profile = String::from(
        r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow process-exec process-fork sysctl-read)
(allow file-read-metadata)
(allow file-read-data
    (subpath "/System/Library")
    (subpath "/usr/lib")
    (subpath "/usr/share")
    (subpath "/bin")
    (subpath "/usr/bin")
    (literal "/dev/null")
    (literal "/dev/urandom")
    (literal (param "PROGRAM"))
    (subpath (param "TEMP")))
(allow file-write* (subpath (param "TEMP")) (literal "/dev/null"))
"#,
    );
    if read_granted {
        profile.push_str("(allow file-read-data (subpath (param \"PROJECT\")))\n");
    }
    if write_granted {
        profile.push_str("(allow file-write* (subpath (param \"PROJECT\")))\n");
    }
    let cwd_param = cwd.to_str().ok_or_else(command_start_error)?;
    let temp_param = temp.to_str().ok_or_else(command_start_error)?;
    let project_param = format!("PROJECT={cwd_param}");
    let temp_param = format!("TEMP={temp_param}");
    let program_param = format!("PROGRAM={}", command.first().ok_or_else(command_start_error)?);
    let mut parameters = vec![project_param, temp_param, program_param];
    let mut environment = codex_mode.then(|| crate::codex_environment::CodexEnvironment::discover(deadline, cancelled));
    if let Some(environment) = &mut environment {
        profile.push_str(
            r#"
(allow network-outbound (remote ip) (literal "/private/var/run/mDNSResponder"))
(allow file-read-data (literal "/private/var/run/mDNSResponder"))
(allow mach-lookup (global-name "com.apple.mDNSResponder" "com.apple.trustd" "com.apple.trustd.agent"))
"#,
        );
        for path in [
            "/Library/Java/JavaVirtualMachines",
            "/private/etc/ssl/openssl.cnf",
            "/private/etc/ssl/cert.pem",
            "/private/etc/hosts",
            "/private/etc/resolv.conf",
        ] {
            environment.allow_read(Path::new(path));
        }
        for (index, path) in environment.read_paths.iter().enumerate() {
            let Some(value) = path.to_str() else { continue };
            let key = format!("CODEX_READ_{index}");
            let filter = if path.is_dir() { "subpath" } else { "literal" };
            profile.push_str(&format!("(allow file-read-data ({filter} (param \"{key}\")))\n"));
            parameters.push(format!("{key}={value}"));
        }
    }
    let mut argv = vec!["/usr/bin/sandbox-exec"];
    for parameter in &parameters {
        argv.extend(["-D", parameter]);
    }
    argv.extend(["-p", &profile]);
    argv.extend_from_slice(command);
    let remaining = deadline.saturating_duration_since(Instant::now());
    let interrupted = cancelled();
    if interrupted || remaining.is_zero() {
        return Ok(crate::process_runner::ProcessOutcome {
            interrupted,
            timed_out: !interrupted,
            ..Default::default()
        });
    }
    ProcessRunner::run_streaming(
        &argv,
        cwd,
        remaining,
        |command| {
            command.env_clear().env("PATH", "/usr/bin:/bin").env("HOME", temp).env("TMPDIR", temp);
            if let Some(environment) = &environment {
                environment.configure(command, temp);
            }
            configure(command);
        },
        cancelled,
        output,
    )
    .map_err(|error| format!("could not run in the macOS workspace sandbox: {error}"))
}

#[cfg(target_os = "linux")]
pub(crate) fn run_sandboxed(
    command: &[&str],
    cwd: &Path,
    temp: &Path,
    SandboxOptions { timeout, read: read_granted, write: write_granted, codex_mode }: SandboxOptions,
    cancelled: &dyn Fn() -> bool,
    output: &dyn Fn(&str),
    configure: impl FnOnce(&mut std::process::Command),
) -> Result<crate::process_runner::ProcessOutcome, String> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let (Some(project_path), Some(temp_path)) = (cwd.to_str(), temp.to_str()) else {
        return Err("Linux workspace paths must be valid UTF-8".into());
    };
    if write_granted && !read_granted {
        return Err("Linux workspace shell writes also require project Read permission".into());
    }

    let mut argv = vec![
        "/usr/bin/bwrap",
        "--unshare-user",
        "--disable-userns",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--die-with-parent",
        "--new-session",
        "--ro-bind",
        "/usr",
        "/usr",
        "--ro-bind-try",
        "/bin",
        "/bin",
        "--ro-bind-try",
        "/lib",
        "/lib",
        "--ro-bind-try",
        "/lib64",
        "/lib64",
        "--ro-bind-try",
        "/etc/ld.so.cache",
        "/etc/ld.so.cache",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--bind",
        temp_path,
        "/tmp",
    ];
    if read_granted {
        let mount = if write_granted { "--bind" } else { "--ro-bind" };
        argv.extend([mount, project_path, "/workspace"]);
    } else {
        argv.extend(["--dir", "/workspace"]);
    }
    let environment = codex_mode.then(|| crate::codex_environment::CodexEnvironment::discover(deadline, cancelled));
    if let Some(environment) = &environment {
        for path in [
            "/etc/hosts",
            "/etc/resolv.conf",
            "/etc/nsswitch.conf",
            "/etc/ssl/certs",
            "/etc/ssl/openssl.cnf",
            "/etc/pki/ca-trust/extracted",
            "/etc/passwd",
            "/etc/group",
        ] {
            if Path::new(path).exists() {
                argv.extend(["--ro-bind-try", path, path]);
            }
        }
        for path in &environment.read_paths {
            if let Some(path) = path.to_str() {
                argv.extend(["--ro-bind-try", path, path]);
            }
        }
    } else {
        argv.push("--unshare-net");
    }
    argv.extend(["--chdir", "/workspace", "--"]);
    argv.extend_from_slice(command);
    let remaining = deadline.saturating_duration_since(Instant::now());
    let interrupted = cancelled();
    if interrupted || remaining.is_zero() {
        return Ok(crate::process_runner::ProcessOutcome {
            interrupted,
            timed_out: !interrupted,
            ..Default::default()
        });
    }
    ProcessRunner::run_streaming(
        &argv,
        cwd,
        remaining,
        |command| {
            command.env_clear().env("PATH", "/usr/bin:/bin").env("HOME", "/tmp").env("TMPDIR", "/tmp");
            if let Some(environment) = &environment {
                environment.configure(command, Path::new("/tmp"));
            }
            configure(command);
        },
        cancelled,
        output,
    )
    .map_err(|error| match &error {
        crate::process_runner::RunError::Start { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            format!("could not run in the Linux workspace sandbox (install Bubblewrap): {error}")
        }
        _ => format!("could not run in the Linux workspace sandbox: {error}"),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn run_sandboxed(
    _command: &[&str],
    _cwd: &Path,
    _temp: &Path,
    SandboxOptions { timeout: _, read: _, write: _, codex_mode: _ }: SandboxOptions,
    _cancelled: &dyn Fn() -> bool,
    _output: &dyn Fn(&str),
    _configure: impl FnOnce(&mut std::process::Command),
) -> Result<crate::process_runner::ProcessOutcome, String> {
    Err("workspace isolation is unavailable on this platform".into())
}

fn timeout_arg(args: &Value) -> Option<u64> {
    match args.get("timeout_seconds")? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn fail(reason: impl Into<String>) -> ToolResult {
    ToolResult::fail(format!("run_command: {}", reason.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    struct Recorder {
        asked: Mutex<Vec<(String, String, u64)>>,
        answer: bool,
    }

    fn ctx(root: &std::path::Path, recorder: &Arc<Recorder>, auto_safe: bool) -> ToolContext {
        let shared = Arc::clone(recorder);
        ToolContext {
            root: Some(root.to_path_buf()),
            exec_granted: true,
            auto_approve_safe: auto_safe,
            approve_command: Box::new(move |command: &str, cwd: &str, timeout: u32, _| {
                shared.asked.lock().unwrap().push((command.to_owned(), cwd.to_owned(), u64::from(timeout)));
                shared.answer
            }),
            ..Default::default()
        }
    }

    fn recorder(answer: bool) -> Arc<Recorder> {
        Arc::new(Recorder { asked: Mutex::new(Vec::new()), answer })
    }

    fn run(args: Value, ctx: &ToolContext) -> ToolResult {
        ExecuteTool::default().execute(&args, ctx)
    }

    #[test]
    fn given_execute_rights_when_root_removal_is_requested_then_both_routes_refuse_before_approval() {
        let approvals = recorder(true);
        // No workspace is linked, so a regression here cannot launch a process.
        let mut context = ctx(Path::new("."), &approvals, true);
        context.root = None;
        context.auto_allow_provider = Box::new(|| vec!["rm -rf /".to_owned()]);
        context.codex_mode = true;
        for tool in [ExecuteTool::default(), ExecuteTool::for_project(GitTool::default())] {
            for auto_safe in [true, false] {
                context.auto_approve_safe = auto_safe;
                for command in ["rm -rf /", "echo ready && /bin/rm -fR -- '/'", "sudo rm --recursive /."] {
                    let result = tool.execute(&json!({"command": command}), &context);
                    assert!(!result.ok, "{command}");
                    assert_eq!(
                        result.output, "run_command: command policy forbids recursive removal of the filesystem root",
                        "{command}"
                    );
                }
            }
        }
        assert!(approvals.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn given_execute_rights_and_a_saved_grant_when_opaque_syntax_is_requested_then_approval_is_one_time() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = recorder(false);
        let mut context = ctx(dir.path(), &approvals, true);
        context.read_granted = true;
        context.write_granted = true;
        let command = "echo hello > output.txt";
        let cwd = ExecuteWorkspace::project_dir(dir.path()).unwrap();
        let key = command_signature::workspace_pin("shell", cwd.to_string_lossy().as_ref(), command);
        context.auto_allow_provider = Box::new(move || vec![key.clone()]);
        context.approve_shell = Some(Box::new(|_, _, _, pin, reason| {
            assert!(pin.is_none());
            assert!(reason.contains("one-time"));
            false
        }));
        let result = ExecuteTool::for_project(GitTool::default()).execute(&json!({"command": command}), &context);
        assert!(!result.ok);
        assert!(result.output.contains("one-time approval"));
        assert!(!dir.path().join("output.txt").exists());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn given_windows_without_write_access_when_a_project_command_is_requested_then_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = recorder(true);
        let result = ExecuteTool::for_project(GitTool::default())
            .execute(&json!({"command": "echo test"}), &ctx(dir.path(), &approvals, true));
        assert!(!result.ok);
        assert_eq!(result.output, "run_command: Windows project shell requires Read, Write and Execute rights");
        assert!(approvals.asked.lock().unwrap().is_empty());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn given_an_unisolated_windows_workspace_when_a_safe_command_is_requested_then_it_still_needs_approval() {
        let dir = tempfile::tempdir().unwrap();
        let approvals = recorder(false);
        let result = ExecuteTool::default().execute(&json!({"command": "ls"}), &ctx(dir.path(), &approvals, true));
        assert!(!result.ok);
        assert_eq!(approvals.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn it_refuses_without_the_execute_right_and_without_a_command() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::default();
        let no_right = ExecuteTool::default().execute(&json!({"command": "true"}), &ctx);
        assert_eq!(no_right.output, "run_command: the project does not grant the Execute right");

        let granted = ToolContext { root: Some(dir.path().to_path_buf()), exec_granted: true, ..Default::default() };
        for args in [json!({}), json!({"command": ""}), json!({"command": "   "})] {
            let result = ExecuteTool::default().execute(&args, &granted);
            assert_eq!(result.output, "run_command: needs a command argument", "{args}");
        }
    }

    #[test]
    fn it_refuses_a_folder_that_is_not_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("not-a-directory");
        fs::write(&not_a_dir, "x\n").unwrap();
        let rec = recorder(true);
        let mut ctx = ctx(dir.path(), &rec, false);
        ctx.root = Some(not_a_dir);
        assert_eq!(
            ExecuteTool::default().execute(&json!({"command": "true"}), &ctx).output,
            "run_command: the project folder is not an existing directory"
        );
    }

    #[test]
    fn a_decline_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("landed");
        let rec = recorder(false);
        let result = run(json!({"command": format!("touch {}", marker.display())}), &ctx(dir.path(), &rec, false));
        assert!(result.output.starts_with("run_command: the user declined to run this command."));
        assert!(!marker.exists(), "a decline runs nothing");
        assert_eq!(rec.asked.lock().unwrap().len(), 1);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn it_reports_the_exit_code_and_both_streams_and_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(true);
        let result = run(
            json!({"command": "pwd; echo out; missing_cmd 2>&1 || echo gone; exit 4"}),
            &ctx(dir.path(), &rec, false),
        );
        assert!(!result.ok, "an exit code of 4 is not success");
        assert_eq!(result.exit_code, Some(4));
        assert!(!result.timed_out);
        assert!(result.output.starts_with("exit code: 4\n--- stdout ---\n"), "{}", result.output);
        assert!(
            result.output.contains(&fs::canonicalize(dir.path()).unwrap().to_string_lossy().into_owned()),
            "the run must run in the project folder: {}",
            result.output
        );
        assert_eq!(
            result.cwd.as_deref().map(|p| fs::canonicalize(p).unwrap()),
            Some(fs::canonicalize(dir.path()).unwrap())
        );
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_clean_run_is_ok_and_says_exit_zero() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(true);
        let result = run(json!({"command": "echo hello"}), &ctx(dir.path(), &rec, false));
        assert!(result.ok);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("hello"));
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_read_only_command_needs_no_person_when_the_safe_gate_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(false);
        let result = run(json!({"command": "ls"}), &ctx(dir.path(), &rec, true));
        assert!(result.ok, "a proven read-only command runs without asking");
        assert!(rec.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn the_same_read_only_command_still_asks_when_the_gate_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(false);
        let result = run(json!({"command": "ls"}), &ctx(dir.path(), &rec, false));
        assert!(result.output.starts_with("run_command: the user declined to run this command."));
        assert_eq!(rec.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_command_that_can_write_is_asked_even_when_its_family_is_trusted_as_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(false);
        let result = run(json!({"command": "rm -r something"}), &ctx(dir.path(), &rec, true));
        assert!(result.output.starts_with("run_command: the user declined to run this command."));
        assert_eq!(rec.asked.lock().unwrap().len(), 1);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_pin_from_an_earlier_always_skips_the_prompt_and_reaches_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let command = "echo pinned";
        let shared = Arc::new(Mutex::new(vec![command_signature::pinned(command)]));
        let source = Arc::clone(&shared);
        let rec = recorder(false);
        let mut context = ctx(dir.path(), &rec, false);
        context.auto_allow_provider = Box::new(move || source.lock().unwrap().clone());
        let result = ExecuteTool::default().execute(&json!({"command": command}), &context);
        assert!(result.ok);
        assert!(result.output.contains("pinned"));
        assert!(rec.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn the_timeout_reaches_the_run_and_is_capped() {
        assert_eq!(timeout_arg(&json!({"timeout_seconds": 5})), Some(5));
        assert_eq!(timeout_arg(&json!({"timeout_seconds": "7"})), Some(7));
        assert_eq!(timeout_arg(&json!({"timeout_seconds": "not-a-number"})), None);
        assert_eq!(timeout_arg(&json!({})), None);
        let capped = timeout_arg(&json!({"timeout_seconds": 10_000})).unwrap().clamp(1, MAX_TIMEOUT_SECONDS);
        assert_eq!(capped, MAX_TIMEOUT_SECONDS);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_slow_run_is_killed_and_says_so_without_faking_an_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(true);
        let started = std::time::Instant::now();
        let result = run(json!({"command": "sleep 30", "timeout_seconds": 1}), &ctx(dir.path(), &rec, false));
        assert!(result.timed_out);
        assert!(!result.ok);
        assert_eq!(result.exit_code, None, "a killed process has no exit code");
        assert!(result.output.starts_with("run_command timed out after 1s (no exit code)"), "{}", result.output);
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "the cap must really kill");
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn it_leaves_no_run_script_behind() {
        let dir = tempfile::tempdir().unwrap();
        let temp = ExecuteWorkspace::temp_dir().unwrap();

        for command in ["echo tidy", "exit 4", "sleep 30"] {
            let rec = recorder(true);
            let mut args = json!({"command": command});
            if command.starts_with("sleep") {
                args["timeout_seconds"] = json!(1);
            }
            let script = stage_script(&temp, command).unwrap();
            let outcome = run_staged(&script, dir.path(), &temp, 1, &|| false, &|_| {});
            fs::remove_file(&script).ok();
            assert!(!script.exists(), "cleanup belongs to the run, not to its success: {command}");
            drop(outcome);
            drop(rec);
        }

        let rec = recorder(false);
        run(json!({"command": "echo No-Tmp-Run"}), &ctx(dir.path(), &rec, false));
        let leftovers: Vec<_> = fs::read_dir(&temp)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry.file_name().to_string_lossy().starts_with("baudet-run-")
                    && entry.path().extension().is_some_and(|ext| ext == "sh")
            })
            .filter(|entry| fs::read_to_string(entry.path()).is_ok_and(|text| text.contains("No-Tmp-Run")))
            .collect();
        assert!(leftovers.is_empty(), "no script left behind for a declined run");
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_script_sees_the_controlled_temp_as_its_tmpdir() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(true);
        let result = run(json!({"command": "echo $TMPDIR"}), &ctx(dir.path(), &rec, true));
        let temp = ExecuteWorkspace::temp_dir().unwrap();
        assert!(result.output.contains(&temp.to_string_lossy().into_owned()), "{}", result.output);
    }

    #[test]
    fn it_declares_the_command_card_and_stays_serial_unless_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let rec = recorder(true);
        let context = ctx(dir.path(), &rec, true);
        assert_eq!(ExecuteTool::default().item_kind(), ItemKind::CommandExecution);
        assert!(
            ExecuteTool::default().can_run_parallel(&json!({"command": "ls"}), &context) != cfg!(target_os = "windows"),
            "without isolation on Windows even a read command needs its own approval"
        );
        assert!(
            !ExecuteTool::default().can_run_parallel(&json!({"command": "rm -r something"}), &context),
            "something that can write does not race"
        );
        assert!(
            !ExecuteTool::default().can_run_parallel(&json!({"command": "ls"}), &ctx(dir.path(), &rec, false)),
            "with the gate off an approval is needed, so no fan-out"
        );
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod workspace_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    #[cfg_attr(target_os = "linux", ignore = "requires Bubblewrap and user namespaces")]
    fn given_a_codex_project_when_network_access_is_requested_then_only_a_one_time_approved_call_can_connect() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let project = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let command = format!("printf verified > /dev/tcp/127.0.0.1/{port}");
        let mut ctx = ToolContext::for_folder(project.path(), true, true, true);
        ctx.codex_mode = true;
        let approvals = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::clone(&approvals);
        ctx.approve_shell = Some(Box::new(move |_, _, _, pin, reason| {
            assert!(pin.is_none(), "elevated grants must never become pins");
            assert!(reason.contains("outbound network"));
            let mut requests = requests.lock().unwrap();
            requests.push(());
            requests.len() == 2
        }));
        let tool = ExecuteTool::for_project(GitTool::read_only());

        let regular = json!({"command":command, "timeout_seconds":5});
        assert!(!tool.uses_codex_mode(&regular, &ctx));
        assert!(!tool.execute(&regular, &ctx).ok);
        assert!(approvals.lock().unwrap().is_empty());
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);

        let elevated = json!({"command":command, "elevated":true, "timeout_seconds":5});
        assert!(tool.uses_codex_mode(&elevated, &ctx));
        assert!(tool.execute(&elevated, &ctx).approval_denied);
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);

        let outcome = tool.execute(&elevated, &ctx);
        assert!(outcome.ok, "{}", outcome.output);
        let (mut stream, _) = listener.accept().unwrap();
        let mut received = String::new();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.read_to_string(&mut received).unwrap();
        assert_eq!(received, "verified");
        assert_eq!(approvals.lock().unwrap().len(), 2);
    }

    #[test]
    #[cfg_attr(target_os = "linux", ignore = "requires Bubblewrap and user namespaces")]
    fn given_a_codex_project_without_trust_when_an_elevated_command_runs_then_it_asks_first() {
        let project = tempfile::tempdir().unwrap();
        let mut ctx = ToolContext::for_folder(project.path(), true, true, true);
        ctx.codex_mode = true;
        let prompts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let requests = std::sync::Arc::clone(&prompts);
        ctx.approve_shell = Some(Box::new(move |_, _, _, _, reason| {
            requests.lock().unwrap().push(reason.to_owned());
            false
        }));
        let tool = ExecuteTool::for_project(GitTool::read_only());

        let outcome = tool.execute(&json!({"command": "echo verified", "elevated": true}), &ctx);

        assert!(outcome.approval_denied, "without trust the elevated call must stop at the gate");
        assert_eq!(prompts.lock().unwrap().len(), 1, "the user is asked exactly once per elevated call");
        assert!(!project.path().join("verified").exists());
    }

    #[test]
    #[cfg_attr(target_os = "linux", ignore = "requires Bubblewrap and user namespaces")]
    fn given_a_trusted_codex_project_when_an_elevated_command_runs_then_it_runs_without_a_prompt() {
        let project = tempfile::tempdir().unwrap();
        let mut ctx = ToolContext::for_folder(project.path(), true, true, true);
        ctx.codex_mode = true;
        ctx.trust_elevated = true;
        // A host that honours the opt-in runs the call straight through, so no approver is wired up.
        let tool = ExecuteTool::for_project(GitTool::read_only());

        let outcome = tool.execute(&json!({"command": "echo verified > marker.txt", "elevated": true}), &ctx);

        assert!(outcome.ok, "{}", outcome.output);
        assert_eq!(fs::read_to_string(project.path().join("marker.txt")).unwrap(), "verified\n");
    }

    #[test]
    fn given_codex_mode_when_the_project_is_not_trusted_then_the_tool_context_keeps_asking() {
        let ctx = ToolContext { codex_mode: true, ..Default::default() };
        assert!(!ctx.trust_elevated, "trust is opt-in, the default still asks for every elevated call");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn given_codex_mode_with_a_developer_folder_when_the_toolchain_is_read_then_it_succeeds() {
        let developer = crate::codex_environment::developer_dir().expect("this machine has a developer folder");
        let clang = developer.join("Toolchains/XcodeDefault.xctoolchain/usr/bin/clang");
        let toolchain = if clang.is_file() { clang } else { developer.join("usr/lib/libxcrun.dylib") };
        let project = tempfile::tempdir().unwrap();
        let temp = ExecuteWorkspace::temp_dir().unwrap();
        let body = format!("head -c 1 '{}' > /dev/null && echo toolchain_readable", toolchain.display());
        let script = stage_script(&temp, &body).unwrap();
        let outcome = run_sandboxed(
            &["/bin/bash", script.to_str().unwrap()],
            project.path(),
            &temp,
            SandboxOptions { timeout: 30, read: true, write: true, codex_mode: true },
            &|| false,
            &|_| {},
            |_| {},
        );
        fs::remove_file(&script).ok();
        let outcome = outcome.unwrap();
        assert!(outcome.stdout.text.contains("toolchain_readable"), "{}", outcome.body());
        assert_eq!(outcome.exit_code, Some(0), "{}", outcome.body());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn given_the_same_toolchain_without_codex_mode_then_the_read_stays_blocked() {
        let developer = crate::codex_environment::developer_dir().expect("this machine has a developer folder");
        let toolchain = developer.join("usr/lib/libxcrun.dylib");
        let project = tempfile::tempdir().unwrap();
        let temp = ExecuteWorkspace::temp_dir().unwrap();
        let body = format!("head -c 1 '{}' > /dev/null && echo unexpectedly_readable", toolchain.display());
        let script = stage_script(&temp, &body).unwrap();
        let outcome = run_sandboxed(
            &["/bin/bash", script.to_str().unwrap()],
            project.path(),
            &temp,
            SandboxOptions { timeout: 30, read: true, write: true, codex_mode: false },
            &|| false,
            &|_| {},
            |_| {},
        );
        fs::remove_file(&script).ok();
        let outcome = outcome.unwrap();
        assert!(!outcome.stdout.text.contains("unexpectedly_readable"), "{}", outcome.body());
        assert_eq!(outcome.exit_code, Some(1), "{}", outcome.body());
    }

    #[test]
    #[cfg_attr(target_os = "linux", ignore = "requires Bubblewrap and user namespaces")]
    fn given_codex_mode_in_an_executable_project_when_a_command_writes_then_it_runs_without_a_prompt() {
        let project = tempfile::tempdir().unwrap();
        let mut ctx = ToolContext::for_folder(project.path(), true, true, true);
        ctx.codex_mode = true;
        ctx.approve_command = Box::new(|_, _, _, _| panic!("the trusted project should run without approval"));
        let tool = ExecuteTool::for_project(GitTool::read_only());

        let result = tool.execute(&json!({"command": "echo verified > marker.txt"}), &ctx);

        assert!(result.ok, "{}", result.output);
        assert_eq!(fs::read_to_string(project.path().join("marker.txt")).unwrap(), "verified\n");
    }

    #[test]
    #[cfg_attr(target_os = "linux", ignore = "requires Bubblewrap and user namespaces")]
    fn given_approved_workspace_commands_when_running_then_the_sandbox_enforces_project_permissions() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let marker = outside.path().join("private.txt");
        fs::write(&marker, "private").unwrap();
        fs::write(project.path().join("input.txt"), "input").unwrap();
        symlink(&marker, project.path().join("outside-link")).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut ctx = ToolContext::for_folder(project.path(), true, true, true);
        ctx.approve_command = Box::new(|_, _, _, _| true);
        let command = format!(
            r#"test "$(cat input.txt)" = input &&
               echo written > output.txt &&
               test -z "${{BAUDET_WORKSPACE_TEST_SECRET+x}}" &&
               test "$HOME" = "$TMPDIR" &&
               /bin/bash -c 'echo temp > "$TMPDIR/child.txt"' &&
               ! /bin/bash -c 'cat outside-link' &&
               ! /bin/bash -c 'echo escaped > outside-link' &&
               ! /bin/bash -c 'echo escaped > "$1"' _ '{}' &&
               ! /bin/bash -c 'echo escaped > /dev/tcp/127.0.0.1/{}'"#,
            marker.display(),
            address.port(),
        );
        let tool = ExecuteTool::for_project(GitTool::read_only());
        let result = tool.execute(&json!({"command": command}), &ctx);
        assert!(result.ok, "{}", result.output);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "private");
        assert_eq!(fs::read_to_string(project.path().join("output.txt")).unwrap(), "written\n");

        ctx.write_granted = false;
        let result = tool.execute(&json!({"command": "echo denied > output.txt"}), &ctx);
        assert!(!result.ok);
        assert_eq!(fs::read_to_string(project.path().join("output.txt")).unwrap(), "written\n");

        ctx.read_granted = false;
        let result = tool.execute(&json!({"command": "cat input.txt"}), &ctx);
        assert!(!result.ok);
    }
}
