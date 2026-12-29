---
name: fix-reviews
description: "toven: Evaluate PR review comments and fix valid patterns across the affected change; only when asked."
user-invocable: true
---

# Fix review comments

1. Collect reviews, inline comments, and thread state:

   ```bash
   gh pr view <n> --json reviews,comments,baseRefName
   gh api graphql -f query='query($owner:String!,$repo:String!,$pr:Int!){repository(owner:$owner,name:$repo){pullRequest(number:$pr){reviewThreads(first:100){nodes{id isResolved comments(first:20){nodes{path body}}}}}}}' -F owner=<owner> -F repo=<repo> -F pr=<n>
   ```

2. Judge each comment against the [engineering standard](../../../docs/engineering.md). Reject what conflicts with it and say why in your report.
3. For each valid comment, name the underlying pattern and fix every instance in the change (`git diff <base>...HEAD`) and its close callers, test-first where behavior changes.
4. Run [validate](../validate/SKILL.md).
5. With authorization, [commit](../commit/SKILL.md) and push, then resolve only the threads whose fix is on the remote:

   ```bash
   gh api graphql -f query='mutation($id:ID!){resolveReviewThread(input:{threadId:$id}){thread{isResolved}}}' -F id=<threadId>
   ```

Never post replies on the maintainer's behalf. Report rejected and undecided threads.
