# TODO

## Working rule

Keep local models away from the frontend.
Do not give them tasks that modify files under `crates/baudet-ui`.

For each implementation prompt, check all affected usages first, keep the diff minimal, and mark the task complete only after a clean compile and passing relevant tests.

## P2 — Workspace security
-  Recover interrupted project writeback automatically.
      A backup manifest records the original paths before writeback. Restore interrupted updates without overwriting independent edits or trusting a manifest supplied by the project. Verify recovery after forced termination.

## P3 — Reliability and storage

-  Report process wait failures as execution errors.
      Show MCP startup errors alongside the affected server.
      **Prompt:** Report when stdout or stderr capture ends before EOF, keep the drain wait bounded, and count omitted bytes from the raw byte buffers. Verify the reporting with incomplete output and truncated multibyte text.
-  Save settings through a uniquely named temporary file with private permissions from creation.
      Test concurrent saves.
      **Prompt:** Cover settings, transcript compaction, and other storage writes that use predictable temporary names. Create unique temporary files with private permissions in the destination directory and preserve atomic replacement. Verify concurrent saves and error handling.
-  Open the window immediately when the protocol is missing or the server is unreachable.
      Let **Scan endpoint** start discovery.
-  Mark interrupted streams as incomplete and prevent the tool loop from acting on an incomplete turn.
-  Finish the turn with an error when a parallel tool fails.
      Enforce thread safety for shared callbacks through Rust's type system.
-  Require an explicit scheme for plain HTTP endpoints.
      Keep support for explicitly configured HTTP servers on the local network.


## Local model tooling

- Add programmatic tool calling so model-written scripts can call registered tools and filter their results locally.
      Return only the script's final output to the model to reduce context use and model round trips.
      Apply the existing project permissions and approval rules to every tool call.
