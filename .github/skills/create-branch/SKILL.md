---
name: create-branch
description: "toven: Create a change-named kbukum/ branch from an up-to-date main when starting new work."
user-invocable: true
---

# Create a branch

1. Check `git status`; uncommitted changes follow you onto the new branch.
2. Branch from fresh `origin/main`, or from the named base when the request stacks the work:

   ```bash
   git fetch origin
   git switch -c kbukum/<change> origin/main
   ```

3. Name the change in short kebab-case (`kbukum/engine-plan-caching`), never a plan, batch, step, or session.

Creating a branch does not authorize commits, pushes, or a pull request.
