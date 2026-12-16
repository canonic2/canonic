---
tags: [desktop, manual]
---

# Native macOS controls

The goal runner has no native macOS UI target. Build and launch this isolated
fixture using the app build instructions, then review the controls manually.

```goal
skip 'Native macOS UI goal automation is not available'
```

```review
Does the app start with its ready state and the destructive actions disarmed?
Does corrected mode make the exception control return ready?
Does Reset clear the fixture's retained-byte result without closing the app?
```
