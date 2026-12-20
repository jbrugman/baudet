Run: `cargo clippy --workspace --all-targets --locked -- -D warnings` before calling anything 'green'.
Run" `cargo fmt --all -- --check`  before calling anything 'green'.

## Code Commenting Guidelines

Keep code comments to an absolute minimum.

- Write self-explanatory code instead of explaining it with comments.
- Do not add comments that describe what the code does.
- Only add comments when they provide genuinely useful context that cannot be clearly understood from the code itself.
- Prefer one short comment (1–2 lines maximum) when clarification is necessary.
- Never add comments to every function, variable, block, or operation.
- Avoid redundant, obvious, verbose, or narrational comments.
- Do not add comments just to document straightforward implementation details.
- Preserve existing useful comments and only modify them when necessary.
- Code comments and function names are in English

**Default rule: No comments unless they are genuinely needed. When in doubt, don't add one.**
