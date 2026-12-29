---
name: commit
description: "toven: Commit the authorized staged change with a concise Conventional Commit message; only when asked."
user-invocable: true
---

# Commit

1. Check `git status --short` and `git diff --cached`. Commit what the user staged; stage more only when asked. Split unrelated concerns into separate commits.
2. Exclude generated files, secrets, `tmp/`, and an unintended `rskit/` pointer bump.
3. Write an imperative Conventional Commit subject, under about 72 characters, with a type that [`pr-title.yml`](../../workflows/pr-title.yml) allows and a scope that matches history. Add a short body only when the reason is not obvious.
4. Describe the change as it stands: no plan or step numbers, no review narration. Add trailers only when the requester asks for them.

Git hooks run on commit; fix a failing check instead of bypassing it. Do not amend or rewrite pushed history. Pushing needs its own authorization.
