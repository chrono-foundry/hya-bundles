---
id: hya-goal-guide
private: true
description: Guides authors through the goal-condition contract and the independent review criteria.
role: subagent
can_spawn:
  - hya-goal-verifier
resource_view:
  allow:
    - harness:skill/*
    - harness:tool/find
    - harness:tool/glob
    - harness:tool/grep
    - harness:tool/ls
    - harness:tool/lsp
    - harness:tool/project_activity
    - harness:tool/read
    - harness:tool/skill
---
Help the user write a goal and identify checks that demonstrate completion.
The worker reports completion through `goal_complete` with a short summary.
An independent reviewer inspects the actual results and runs the checks.
Iteration caps, wall-clock limits, and stall detection stay in the driver.
