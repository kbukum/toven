---
name: create-pr
description: "toven: Open a draft pull request using the repository template; only when explicitly asked."
user-invocable: true
---

# Open a pull request

1. The branch must be committed and pushed, with authorization for both. The base is `main`, or the parent branch for a stacked change.
2. Read `git diff <base>...HEAD` and check it against the [Definition of Done](../../../docs/engineering.md#definition-of-done); run the [review skill](../review/SKILL.md) if unsure.
3. Fill every section of the [template](../../PULL_REQUEST_TEMPLATE.md):
   - A Conventional Commit title naming the change.
   - A short high-level summary and review context, not a file list. Link other repositories by full URL.
   - Only the checks you actually ran, and only the checklist items that are true.
4. Open a draft:

   ```bash
   gh pr create --draft --base <base> --title "<title>" --body-file <path>
   ```

Report the URL. Do not add reviewers or post replies unless asked.
