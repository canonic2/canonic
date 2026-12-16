---
args:
  controls:
tags: [desktop, controls]
---

# Bounded desktop control model

Build acme-controls with the documented CMake target and pass its absolute path.
This executes the shared control model, not the native desktop UI.

```goal
run ${{ controls }}
stdout contains 'Acme desktop controls ready'
```
