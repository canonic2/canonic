---
tags: [desktop, manual]
---

# Native Windows and Linux controls

Build and launch this fixture on its native host. The goal runner has no native
desktop UI target; this checklist must not be reported as an automated pass.

```goal
skip 'Native Windows/Linux UI goal automation is not available'
```

```review
Does the selected native app show its ready state and disarmed destructive controls?
Does corrected mode make the caught exception return ready and retention return zero?
Does Reset clear retained fixture state and leave the app responsive?
```
