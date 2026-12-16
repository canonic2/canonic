---
args:
  device:
  app:
tags: [mobile, flutter, smoke]
---

# Flutter controls and relaunch

Build and install the fixture first. Pass its platform-specific app ID:
Android com.example.acme.acme_diagnostics, iOS com.example.acme.acmeDiagnostics.
Leave uncaught-error mode disabled.

```goal
open ${{ device }} ${{ app }}
expect text 'Acme ready' within 20s
click testid acme-corrected
expect testid acme-corrected is on
scroll to button reset
click button reset
expect text 'Acme reset' within 10s
screenshot controls
relaunch
expect text 'Acme ready' within 20s
expect testid acme-corrected is off
screenshot relaunched
close
```
