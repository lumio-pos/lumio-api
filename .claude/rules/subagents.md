# Subagents

Match the agent to the weight of the task:

- `researcher`: one lookup in docs, the web or this repository, or one mechanical task with an exact spec.
- `implementer`: a scoped code change whose goal and files are known.
- `reviewer`: a design decision, a security question, a hard bug, or the review of finished work.

Rules:

- Any other subagent, built-in or from a plugin, gets an explicit model: `haiku`, `sonnet` or `opus`, by the same split. Never let it inherit another model.
- Give each subagent one task, the files involved and the report you expect. Check its result before using it.
- Subagents do not commit, push or open pull requests unless the brief says so.
