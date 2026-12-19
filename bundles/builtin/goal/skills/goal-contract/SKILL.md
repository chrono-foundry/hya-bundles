---
name: goal-contract
description: Use when authoring or reviewing a structured goal condition (the five `##` sections) for hya goal mode, or when defining the checks for independent review.
---

# Goal condition contract

A structured goal condition uses exactly these five `##` sections, in order:

1. `## Objective` — one sentence, no success language inside it.
2. `## Success criteria` — binary, deterministic statements only. Reject
   "works well", "clean", "done": every criterion must be checkable without
   judgment.
3. `## Verification` — the exact commands that decide each criterion (fenced
   code block, backtick-quoted command, or a `$ ` line). A criterion without a
   command is not a criterion.
4. `## Boundaries` — scope edges and a denylist of forbidden actions/paths.
5. `## Stop conditions` — explicit stop and escalation triggers, including the
   attempt cap. "Until it works" is not a stop condition.

Ask for clarification if a condition has no checkable signal, permits uncapped
iteration or lets the worker certify its own success.

# Independent review

Call `goal_complete` with a brief account of the result and where to verify
it. The reviewer inspects the output independently and runs the checks in
the goal.

1. Map each success criterion to current evidence from the workspace.
2. Check the full scope of each claim.
3. Return `met=false` if evidence is ambiguous.
4. Never redefine success as a smaller or already-completed subset.
5. Budget exhaustion is not completion.
6. A boundary violation or triggered stop condition prevents achievement even
   when the requested deliverable appears complete.
