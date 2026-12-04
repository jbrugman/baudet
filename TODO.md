# TODO

## Working rule

Keep local models away from the frontend.
Do not give them tasks that modify files under `crates/baudet-ui`.

For each implementation prompt, check all affected usages first, keep the diff minimal, and mark the task complete only after a clean compile and passing relevant tests.

## Harness design recommendations

Source is [Harness Engineering, §16](https://arxiv.org/pdf/2609.00006#page=67). The list focuses on Baudet's local-model desktop workflow.

1. **Linear loop and independent turn policies — Done.** The loop evaluates independent policies for context, iteration, reply retries and repeated calls. The context ceiling takes precedence over the iteration limit and also governs queued steering.
2. **Provider abstraction and model metadata — Done.** Endpoint detection, Responses and Chat Completions adapters, model context windows and an optional thinking switch. **Follow-up** Validate compatibility on a repeatable matrix of local servers and models.
3. **Small built-in tool surface — Done.** File read, file edit, Git and shell, exposed according to project rights. **Follow-up** Add tools when local-model task runs show a recurring failure the current tools cannot address.
4. **Deferred tools for large catalogs — Conditional.** The built-in catalog stays below the paper's approximate 15-tool threshold. **Remaining** Defer discovery and schema injection when configured MCP servers push the catalog above that threshold.
5. **Edit contracts appropriate to local models — Done.** Exact-first replacement with bounded whitespace and indentation recovery, ambiguity refusal and preview verification. **Follow-up** Measure recovery rates and false matches across local models before broadening the matcher.
6. **Hierarchical Markdown instructions — Partial.** Optional user guidance, project-root conventions and ancestor AGENTS files loaded when explicit file tools touch a subtree. **Remaining** Extend scoped discovery to other structured tools where they can reliably declare their affected paths.
7. **Proactive and reactive compaction — Done.** A threshold below the context window, a verbatim recent tail, incremental summaries and overflow recovery in automatic mode. **Follow-up** Measure decision retention on long tasks across local models.
8. **Deterministic code retrieval — Done.** File reads, Git and shell-based search. **Follow-up** Introduce an inexpensive symbol lookup if measured tasks need it.
9. **Approval modes and permissions — Partial.** Off, Ask and Auto, per-project Read/Write/Execute and explicit shell approval for commands without a matching rule. **Remaining** Add a dedicated read-only planning mode and align approval semantics across tools.
10. **OS sandbox and audit trail — Partial.** Platform isolation plus local session and tool records. **Remaining** Verify full policy and audit coverage for shared or automated deployments.
11. **Declarative safety and a non-overridable floor — Partial.** A bundled hard-rule table takes precedence over approval, recognized read-only commands and saved grants. **Remaining** Expand policy coverage based on observed needs and add independently configurable rules if a shared deployment requires them.
12. **Single-agent first — Done.** One agent per turn with parallel execution of eligible tool calls. **Follow-up** Require evidence of a context-isolated workflow before adding delegation.
13. **ACP host integration — Done.** Editors can launch the ACP server with `baudet-ui --acp` and use the shared Rust runtime for chat and project file tools.
14. **Skills and MCP — Done.** Project Skills provide workflows and MCP connects external tools. **Follow-up** Add provenance and trust management if Baudet adds third-party skill installation.
15. **Avoid generic agent frameworks — Done.** The Rust runtime owns streaming, turns, policies and tool execution. **Follow-up** Retain direct visibility into requests and responses as integrations grow.
16. **Avoid a vector index for code — Done.** Code retrieval uses deterministic tools. **Follow-up** Reconsider only if a held-out local task set shows a measurable benefit.
17. **Task-oriented tool APIs — Done.** Built-in tools group common operations and external APIs enter through MCP. **Follow-up** Keep new integrations focused on useful tasks.
18. **Cheap stuck detection — Done.** Stop before the third consecutive identical call and cap empty replies and tool rounds. **Follow-up** Evaluate a turn-wide elapsed-time cap and protection for alternating failure cycles.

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
-  **Done.** Mark streams that end without a provider completion signal as incomplete and suppress tool calls from the interrupted turn.
-  Finish the turn with an error when a parallel tool fails.
      Enforce thread safety for shared callbacks through Rust's type system.
-  Require an explicit scheme for plain HTTP endpoints.
      Keep support for explicitly configured HTTP servers on the local network.


## Local model tooling

- Add programmatic tool calling so model-written scripts can call registered tools and filter their results locally.
      Return only the script's final output to the model to reduce context use and model round trips.
      Apply the existing project permissions and approval rules to every tool call.
