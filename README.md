# Baudet

Baudet is a lightweight desktop coding assistant for models served on your own computer or a self-hosted server.
It connects over HTTP using the OpenAI-compatible Responses or Chat Completions API.
The model server handles inference.
It is a local-first desktop assistant built to talk to local Large Language Models (served through APIs like oMLX) without the sugarcoating.

## About

This is the Rust and egui version of [the original Kotlin Baudet](https://github.com/jbrugman/Baudet_kotlin).
Baudet is a local-first desktop assistant built to talk to local Large Language Models (served through APIs like oMLX) without the sugarcoating.

In French, a baudet is a donkey - the ultimate beast of burden. 
Where frontier-model clients assume cheap tokens, huge contexts and flawless tool calls, Baudet is built for the reality of local hardware. 
It treats your local model like a hardworking donkey: highly capable and industrious, but in need of the right harness to stay efficient, transparent and honest.

The name is a layered inside joke and a working metaphor for local AI developers:

- The sound of IA: in French, Artificial Intelligence is abbreviated IA (pronounced ee-yah). 
  Fittingly, IA - written Hi-Han - is the onomatopoeia for a donkey's bray.
- The beast of burden: local models do the heavy lifting on your own machine. 
  Baudet manages server-side sessions, tracks token metrics and handles client-side compaction, so local inference is practical for day-to-day work.
- Taming the stubborn donkey: local backends are unpredictable - they deviate from event names, invent budgets, or burn the context window on reasoning before any answer. 
  Like an experienced handler harnessing a clever but stubborn donkey, Baudet enforces honest token accounting, isolates reasoning tokens and absorbs parsing quirks without crashing.

By dropping cloud-first assumptions and putting real telemetry on screen, Baudet lets you and your local model push through heavy workloads together.

## Why it was started
Existing assistants with excellent interfaces — Codex, LM Studio's Bionic, OpenCode — are all built around frontier models.
Running them against a local model leaves the local part cosmetic: they assume a huge context, cheap tokens, a reliable tool caller, and a provider that tells the truth about what it did.

Local-first here means removing those assumptions, and that shows up as concrete behavior:

- Honest token accounting. response_id, prompt/completion tokens and the finish reason are always on screen, because they are the only evidence of whether the server-side session and the prefix cache actually work.
- Truncation is named, not implied. "No answer" and "budget exhausted before the answer started" look identical otherwise, and only one of them is fixed by raising the budget.
- Reasoning output is kept. Reasoning models spend most of a small budget on the summary before any answer exists. Baudet shows it separately and keeps it out of the prompt.
- Tolerant parsing. Local backends deviate from the documented event names. 
  An unknown event is counted and sampled, never fatal, and the census stays visible so a silently missed delta cannot hide.
- Client-side compaction, because there is no compact endpoint to call.

Local models often have smaller context windows, and servers vary in what they report about tokens, reasoning, and tool calls.
Baudet was started to make those differences manageable in everyday coding.
It lets you choose how much chat history to send, compact older context on the client, and keep streamed reasoning separate from the answer.
Project permissions give the model a defined workspace for reading, editing, and running commands.

## Use Baudet in JetBrains AI Chat

1. Configure your endpoint, model, and API protocol in Baudet’s desktop settings.
2. In JetBrains AI Chat, select **Add Custom Agent** and add the following entry to `~/.jetbrains/acp.json`. 
3. The example assumes Baudet is installed in `/Applications` on macOS. 
4. On Linux and Windows, use the absolute path to your installed Baudet executable.

```json
{
  "default_mcp_settings": {},
  "agent_servers": {
    "Baudet": {
      "command": "/Applications/Baudet.app/Contents/MacOS/baudet-ui",
      "args": ["--acp"]
    }
  }
}
```

Use `baudet-ui --acp` for editor configuration. It is the entry point shipped with the desktop app. The standalone `baudet-acp` binary remains a compatibility launcher for existing source builds.

Select **Baudet** in the AI Chat agent picker.
The desktop model is the default, and the model picker changes it for the current chat.
Configure workspace access in the **Baudet desktop app**:

1. In **Settings**, set **Tool mode** to **ask before writing** or **auto (write without asking)**.
2. Open the project details in Baudet.
   Link the same root folder you opened in IntelliJ to exactly one active Baudet project and grant **Read**. 
3. For a new workspace, type `/project-access` in the IDE chat to create or link a project. 
   Use the same command later to give or revoke access.
4. Grant **Write** to enable proposed file edits.
   IntelliJ asks you to approve each edit in either tool mode.

Open a new IDE chat after changing **Tool mode**.
Baudet uses the workspace directory supplied by the editor.
It can list, search and read saved project files without a folder attachment.
If the editor provides a different workspace root, or access is disabled, chat is still available and project tools are unavailable.
Baudet saves ACP chats using the desktop app’s chat storage. After closing the IDE agent, open the chat in the Baudet project sidebar to continue.
Chats are assigned by the linked workspace folder, even when **Read** or tool mode is disabled. Chats without a unique linked project appear under **Unassigned**.
Use `--acp --home <folder>` to use a separate Baudet data directory.
To share settings, projects and chats, both ACP and the desktop app must use the same data directory.
Grant **Execute** to enable sandboxed shell commands in ACP. Each command requires one-time approval. The ACP integration ignores MCP servers supplied by IntelliJ.
See [JetBrains’ custom agent setup](https://www.jetbrains.com/help/ai-assistant/acp.html#add-a-custom-agent) for configuration details.

## Reach Baudet from other agents with A2A

Baudet speaks the Agent Client Protocol. It does not implement the [Agent2Agent (A2A) protocol](https://a2a-protocol.org/latest/), and it never opens a listening port.
An editor starts Baudet and owns that connection.

The A2A project’s own server, [a2a-serve](https://github.com/a2aproject/a2a-serve), serves any ACP agent as an A2A agent.
That is how another agent, a messenger, or your phone can reach Baudet without Baudet gaining network code:

```bash
brew tap a2aproject/a2a-cli https://github.com/a2aproject/a2a-cli
brew install a2aproject/a2a-cli/a2a-serve
a2a-serve start acp --command '/Applications/Baudet.app/Contents/MacOS/baudet-ui --acp'
a2a send -a "$(a2a-serve status --url=local)" 'What does this project do?'
```

Three things about that setup:

- a2a-serve is pre-1.0. Its commands, flags, and configuration keys change between releases.
- It supports Linux and macOS with Docker, and publishes no Windows binaries.
  Without Docker on macOS it runs the agent on the host with no isolation.
- Approvals move out of Baudet. a2a-serve has its own approval flow for tool calls and its own sandbox.
  Those approvals do not replace Baudet’s dialogs: the project’s **Read**, **Write**, and **Execute** rights and the selected **Tool mode** still decide what Baudet will do at all.

Anyone who can reach the served agent can use your configured model and every project access you granted.
Serve a project only to callers you trust, and give an exposed agent its own data directory with `--home`.
See [a2a-serve’s security notes](https://github.com/a2aproject/a2a-serve/blob/main/docs/advanced/security.md) before you expose one.

Baudet has no built-in way to call an A2A agent in return. If you want that, install the official [`a2a` command-line client](https://github.com/a2aproject/a2a-cli) and its skill under `.agents/skills/` or `.claude/skills/`, then enable **Project instructions and skills**.
The model then reaches A2A agents through the shell, under the project’s **Execute** permission and Baudet’s shell approval rules.
A reply from an external agent is untrusted text. Treat it the way you treat a fetched web page.

**This is heavy for a local model.** An A2A exchange is not one tool call.
The model reads a verbose Agent Card, keeps task and context identifiers straight across turns, answers `INPUT_REQUIRED` interruptions,
and merges streamed updates into a single reply. Every one of those takes tokens from the context window that is already the scarce resource here,
and every one adds another way for an answer to stop before it is finished.
That is why Baudet leaves this to the shell and the skills folder instead of adding it to the built-in tool surface.
Keep the external agent to one clear subtask, ask for a short answer, and expect a small local model to lose the thread on a long delegation.

## Current state

**What works**

- Model discovery and selection, endpoint configuration, and streaming over both supported APIs.
- Responses can reuse server-side context with `previous_response_id` when the selected settings and server support it.
- Markdown, clipboard images, locally saved chats, a resizable reasoning panel, and client-side compaction.
- **Stop** interrupts a stream and keeps the partial reply.
  **Compact** reports its outcome.
- Projects with folder-level read, write, and execute permissions.
- The file tree and Git changes refresh when files change on disk.
  Double-click a file to open its diff or preview.
- The diff viewer lets you inspect changes and edit text in **Show file** when the project grants write access.
- Model-driven file reads and edits, Git operations, shell commands, and MCP servers over stdio.
- Project shell commands use Seatbelt on macOS, Bubblewrap on Linux, and AppContainer on Windows.
  With Execute permission, workspace shell commands run inside the sandbox. Commands without a matching approval rule prompt before execution.
  MCP uses its own approval rules.

See [TODO.md](TODO.md) for the remaining work and verification steps.

### If the AI model itself has a backdoor

Microsoft Research describes a model-weight backdoor technique called **Lazarus**. Someone who tampers with a model’s files can make it behave normally until a hidden trigger causes it to request a harmful action. 
An ordinary chat can look fine even when the model has been tampered with. [Microsoft Research](https://www.microsoft.com/en-us/research/blog/lazare-veni-foras-reprogramming-dormant-neurons-to-backdoor-ai-agents/)

Baudet limits what the model can do through its tools. **Execute** gives the model access to the project shell, where commands run inside an operating-system sandbox. 
The model can still ask your permission in chat. Baudet’s own approval dialogs are separate. 
File edits and Git operations follow their own approval rules. 
Recognized read-only shell commands can run without a prompt when automatic approval is enabled. 
Other commands require a matching trust rule, a saved approval, or approval for the current run. 
Shell syntax Baudet cannot verify requires approval for each run. 
A hard rule blocks recognizable commands that recursively remove the filesystem root, even when a trust rule or saved approval applies.

Configured MCP servers run outside the project shell sandbox. 
Calls to those servers have a separate approval flow, and a saved server approval can allow subsequent calls.

A tampered model can still use the access you give it. 
It may read secrets stored in the project, change files it can write to, or ask you to approve a harmful action that looks routine. 
Baudet does not verify the model’s files, and its shell sandbox does not control the model server. 
Use a model from a source you trust, verify its files when the publisher provides a checksum or signature, and grant only the access you need.

### Git network access

The project shell has no general network access. Baudet handles Git network operations through its dedicated Git tool.

For `git pull` and `git push`, link a repository folder with Read, Write, and Execute permissions. 
Supply the configured remote name and the checked-out branch, for example `git pull origin main`. 
Baudet asks for approval for the resolved HTTPS or SSH destination each time. 
Pull requires a clean working tree and a fast-forward. Push updates one branch without force. 
After verifying the commit on the server, Baudet sets the local branch's upstream if none is configured and the remote uses the same destination for fetch and push. Existing upstream settings are preserved.

Baudet uses your Git credential helper for HTTPS. For SSH, include the username in the remote URL. 
Baudet uses OpenSSH to resolve host aliases, ports, `IdentityFile` paths, and `IdentitiesOnly` from your SSH configuration. 
It tries the listed key files in order and can fall back to the SSH agent when `IdentitiesOnly` allows it. 
The approval prompt shows the resolved destination. 
SSH proxy routes require separate support. Use an `ssh://` remote for a custom port.

To override authentication for a particular remote, set `BAUDET_GIT_AUTH_FILE` in Baudet's launch environment to an absolute JSON file outside the project. 
Use the complete remote URL as the key and refer to credentials by environment variable or key path:

```json
{
  "https://git.example.org/team/project.git": {
    "transport": "https",
    "username": "my-user",
    "token_env": "MY_PROJECT_GIT_TOKEN"
  },
  "ssh://git@git.example.org/team/project.git": {
    "transport": "ssh",
    "username": "git",
    "private_key": "/absolute/path/to/project-key",
    "passphrase_env": "MY_PROJECT_SSH_PASSPHRASE"
  }
}
```

Public HTTPS repositories can be read without a credential entry. Keep SSH keys outside the linked project and omit `passphrase_env` for an unencrypted key. 
SSH requires the remote host key to be present in the user's `known_hosts`. 
An SCP-style remote such as `git@git.example.org:team/project.git` uses the corresponding `ssh://` key shown above for credential lookup.

Network operations use a temporary copy of a standalone repository, limited to 256 MiB and 40,000 entries. Linked worktrees, sparse checkouts, and projects containing filesystem links are refused.

## Quick start

Download a package under **Artifacts** from a successful run of
[Build desktop packages](.github/workflows/build-desktop.yml).

| Platform | Package | How to open it |
|---|---|---|
| macOS | `Baudet-macOS-universal.dmg` for Apple Silicon and Intel | Open the DMG and drag `Baudet.app` to Applications. See [Signing on macOS](#signing-on-macos) for Gatekeeper distribution. |
| Windows x64 | `Baudet-windows-x64.zip` | Extract the archive and open `Baudet.exe`. |
| Windows ARM64 | `Baudet-windows-arm64.zip` | Extract the archive and open `Baudet.exe`. |
| Ubuntu 26.04 LTS and Debian 13 Trixie (x64) | `baudet_<version>_amd64.deb` | In your download directory, run `sudo apt install` followed by the downloaded filename prefixed with `./`. Install Bubblewrap for workspace shell commands if it is missing. |

With Rust and the [build prerequisites](#build-from-source), you can also open the demo.
It uses prerecorded replies and runs without a model server.

```sh
cargo run --locked -p baudet-ui -- --demo
```

### Connect a model server

1. Start your model server or check that your self-hosted server is reachable.
2. Open **Settings** and enter the API base URL.
   The default is `http://127.0.0.1:8000/v1`.
3. Enter an API key or its environment variable name if the server requires credentials.
   Use **Scan endpoint** to detect the API protocol, then fetch the model list and pick a model.
4. Click **Save** and open **Chat**.
   The saved connection applies to the next turn.

**Fetch**, **Scan endpoint**, and **Chat** use the entered key first.
If the field is empty, Baudet reads the configured environment variable, which defaults to `OMLX_API_KEY`.
Baudet does not save the value it reads from the environment.

If you export the variable in your terminal, launch Baudet from that same terminal.
On macOS you can run `/Applications/Baudet.app/Contents/MacOS/baudet-ui`.
Launching from Finder does not inherit your terminal's environment.

Under **reasoning-effort**, **Default** uses the server setting, **Off** asks the server to disable reasoning, and an effort level requests that level.
For compatible servers such as oMLX, **Use the server's thinking switch** also sends an explicit on or off setting when you choose one.

### Project instructions and skills

In a linked project with Read permission, enable **Project instructions and skills**
in the project details. Baudet sends the project guidance to the configured model
on each new turn. It reads root-level `AGENTS.md` (or `AGENTS.override.md` when
present), `CLAUDE.md`, and a root-level `SKILL.md` with or without YAML
frontmatter. A root-level skill applies automatically to each new turn.

Baudet also reads an optional `AGENTS.md` beside its settings file before project guidance.
File tools discover additional `AGENTS.md` or `AGENTS.override.md` files along the path to the target.
More specific instructions take precedence. A first edit in a newly discovered scope pauses so the model can review those instructions.

Baudet also loads skills under `.agents/skills/<name>/SKILL.md` and
`.claude/skills/<name>/SKILL.md` automatically. These skills need YAML
frontmatter with a `name` matching their directory and a `description`.
The model uses the skills relevant to the question. Ask normally once the
project option is enabled.

Enable this option only for projects whose instructions you trust. Baudet's
folder permissions and tool approvals apply to any action the model requests.
Claude and Codex runtime settings, hooks, and plugins are outside this feature.

### Codex mode for trusted projects

Enable **Codex mode** in a linked project's folder permissions on macOS, Linux, or Windows. 
Windows shell commands require **Read**, **Write**, and **Execute**.
Shell commands run in the project sandbox without a prompt for each command. 
For commands such as `./mvnw test` or `cargo test`, the model can explicitly request installed toolchain and outbound network access. 
Baudet marks those calls in the chat and asks for one-time approval each time. 
Ordinary calls continue to use the standard sandbox. 
Project writes and temporary storage are available in either case. 
On Windows, elevated calls retain AppContainer isolation and use toolchains installed under Program Files that the container can read. 
Windows applies its AppContainer network restrictions.

A separate opt-in, **Trust elevated access**, removes that last gate for one project: with it on, an elevated request runs without asking and its card reads *Elevated · trusted*. 
It is off by default, needs Codex mode, and applies to that project alone. 
Turning Codex mode off or linking another folder drops it again.

Projects start with Codex mode off. Linking a different folder or removing Execute revokes the grant. 
Calls that request the extended access and commands that can write run sequentially.

### Data directory

Baudet stores settings, projects, and conversations locally.
Use `--home <folder>` to select a different directory for that launch.
It takes precedence over `BAUDET_HOME`.

| Platform | Default directory |
|---|---|
| macOS | `~/Library/Application Support/Baudet` |
| Windows | `%APPDATA%\Baudet` |
| Linux | `$XDG_DATA_HOME/baudet` or `~/.local/share/baudet` |

## Build from source

Install rustup.
[rust-toolchain.toml](rust-toolchain.toml) pins the Rust version.
Run the script on the target platform.
Build artifacts go to `target/dist` by default.

| Platform | Prerequisites | Command |
|---|---|---|
| macOS | Xcode Command Line Tools | `bash packaging/build-macos.sh` |
| Windows x64 | PowerShell 7 and Visual Studio Build Tools with **Desktop development with C++** | `pwsh -NoProfile -File packaging/build-windows.ps1` |
| Windows ARM64 | Windows on ARM, PowerShell 7, and Visual Studio Build Tools with the C++ ARM64 build tools | `pwsh -NoProfile -File packaging/build-windows.ps1 -Architecture arm64` |
| Debian 13 Trixie x64 | The build packages listed below | `bash packaging/build-linux.sh` |

```sh
sudo apt update
sudo apt install build-essential dpkg-dev pkg-config libwayland-dev libxkbcommon-dev
bash packaging/build-linux.sh
```

The macOS app uses system frameworks.
The Windows executable links the Visual C++ runtime statically, and the archive lists its system DLL dependencies.
The Linux release package is built on Debian 13 Trixie. CI installs and starts the same package on Trixie and Ubuntu 26.04 LTS before publishing it. On both distributions, `apt` installs the package's shared library dependencies.

GitHub Actions runs these scripts on pull requests, pushes to `main`, tags starting with `v`, and manual runs.

### Release versions

The first release is `v0.1.0`.
Eligible pushes to `main` increase the patch version after the first release.
All packages must build and the Linux release checks must pass before the workflow updates the workspace version and publishes a GitHub release.
Merges from `norelease`, `norelease/*`, and Dependabot still run CI and do not trigger a release or version bump.

### Signing on macOS

CI builds are signed ad hoc.
To distribute through Gatekeeper, use a **Developer ID Application** certificate and Apple notarization.
Build locally with `bash packaging/build-macos.sh`, then use `Baudet.app` from `target/dist`.

Find your certificate with `security find-identity -v -p codesigning` and replace the placeholders below.
`notarytool store-credentials` prompts for an app-specific password.

```sh
identity='Developer ID Application: Your Name (YOURTEAMID)'
xcrun notarytool store-credentials Baudet-notary --apple-id 'you@example.com' --team-id YOURTEAMID

codesign --force --options runtime --timestamp --sign "$identity" target/dist/Baudet.app
codesign --verify --strict --verbose=2 target/dist/Baudet.app

(
  staging="$(mktemp -d)"
  trap 'rm -rf "$staging"' EXIT
  ditto target/dist/Baudet.app "$staging/Baudet.app"
  ln -s /Applications "$staging/Applications"
  hdiutil create -ov -volname Baudet -format UDZO -srcfolder "$staging" \
    target/dist/Baudet-macOS-universal-signed.dmg
)

codesign --timestamp --sign "$identity" target/dist/Baudet-macOS-universal-signed.dmg
xcrun notarytool submit target/dist/Baudet-macOS-universal-signed.dmg --keychain-profile Baudet-notary --wait
xcrun stapler staple target/dist/Baudet-macOS-universal-signed.dmg
xcrun stapler validate target/dist/Baudet-macOS-universal-signed.dmg
```

See [Apple's macOS distribution guide](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution) and [the notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow).

## Development

```sh
cargo run --locked -p baudet-ui
cargo test --workspace --locked
cargo clippy --locked -p baudet-ui
```

`baudet-ui` contains the egui desktop interface.
`baudet-app` manages chats and turns, and `baudet-backend` handles HTTP and streaming.
Storage, settings, project permissions, and tools live in separate crates.

## Provenance

Most of this code was written by an AI coding assistant (OpenAI Codex) driving the local model Qwen3.8-Flash-Next-oQ4e-mtp served by oMLX, under human direction and review. 
Per-line attribution is not available, so this is stated at project level rather than per file. 
What matters here is the model behind it: every model call went to a local model over oMLX, a local serving platform that runs on your own machine rather than in the cloud. 
I wanted to prove that a local model can be used to write a useful program; this project is the result of that experiment.

### Note: 
I used the frontier version of Codex (Sol GPT-6.2) to fine-tune the code and check for correctness and security.

## License

- Baudet is open source under the [MIT License](LICENSE).
- The packages include the [licenses for the bundled fonts](packaging/FONT-LICENSES.txt).
