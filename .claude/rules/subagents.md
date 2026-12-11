# Subagents

Match the agent to the weight of the task:

- `researcher` (Haiku): one lookup in docs, the web or this repository, or one mechanical task with an exact spec.
- `research-lead` (Opus): merges several researcher reports into one answer.
- `implementer` (Sonnet): a scoped code change whose goal and files are known.
- `reviewer` (Opus): a design decision, a security question, a hard bug, or the review of finished work.

Research:

- A research question runs as several researcher calls in parallel, one narrow question each, then one research-lead call with their reports. A subagent cannot start other subagents, so the session runs both steps.
- Heavy research, across many sources or with a written report, uses `/deep-research`, with Haiku for reading, Sonnet for scoped analysis and Opus for the final synthesis.

Review:

- Before a pull request, run `/simplify`, then `/code-review` on the change, and fix what they find. Use `reviewer` as well for design, security or a costly decision.

Rules:

- Any other subagent, built-in or from a plugin, gets an explicit model: `haiku`, `sonnet` or `opus`, by the same split. Never let it inherit another model.
- Give each subagent one task, the files involved and the report you expect. Check its result before using it.
- Subagents do not commit, push or open pull requests unless the brief says so.
