---
name: fix-issue
description: "toven: Investigate a GitHub issue, fix its root cause, and validate affected behavior."
user-invocable: true
---

# Fix an issue

One issue, or one cluster of duplicates, at a time.

1. Read it with its comments: `gh issue view <n> --comments`. Extract the symptom, the expected behavior, and a reproduction.
2. Reproduce it as a failing test before fixing. If you cannot reproduce it, report that instead of guessing.
3. Trace from the CLI down to where the defect originates and fix it there, following the [stance](../../../docs/engineering.md#stance) and [placement rules](../../../docs/engineering.md#placement-and-layering). A shared concern is fixed in [its owner](../../../docs/concern-owners.md).
4. For anything beyond a local change, use [create-plan](../create-plan/SKILL.md).
5. Run [validate](../validate/SKILL.md) and [review](../review/SKILL.md).

If the issue is invalid, already fixed, or working as designed, report the evidence and change nothing. Leave edits uncommitted unless asked; let the pull request close the issue with `Closes #<n>`.

## Acceptance

- The reproduction no longer fails and has a regression test.
- The [Definition of Done](../../../docs/engineering.md#definition-of-done) holds.
