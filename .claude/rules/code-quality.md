# Code quality

Applies to every change. The gates that check it are in `CONTRIBUTING.md`, "Before a pull request".

## Scope

- Do what the task asks and nothing else. No unrelated renames, reformatting or fixes in the same pull request. Name them in Notes instead.
- Write the simplest code that works today. No abstraction, option, parameter or layer for a need that does not exist yet. Extract shared code at the third use, not the second.
- Follow the patterns already in the code around the change.

## What the code must not contain

- Dead code, commented-out code, unused imports, parameters or dependencies.
- `TODO`, `FIXME`, `XXX`, stub bodies or placeholder values. Unfinished work goes in the pull request Notes.
- Forced unwraps (`unwrap`, `expect`, `!!`) outside tests and startup.
- Swallowed errors. Every failure has a typed error or a defined state the user sees.
- Secrets, keys or real customer data.
- Hand edits to generated files. Regenerate them.

## Comments and text

- A comment says why the code is written this way. Never what it does or how it got there.
- Code, identifiers, comments, logs, commits and docs are in English. UI text follows `CLAUDE.md`.
- README, docs, comments, commit and pull request text are short and specific. No filler words (comprehensive, robust, seamless), no emoji, no restating the code.

## Tests

- Tests check behaviour through the public interface, not internals.
- A bug fix ships with a test that fails without the fix.

## Dependencies

- An agent asks before adding a dependency: its name, why it is needed, and a link to it.
- Every new dependency is listed in the pull request Notes with the reason.
