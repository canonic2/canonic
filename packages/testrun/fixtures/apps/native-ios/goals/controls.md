---
args:
  device:
  app: com.example.acme.diagnostics
tags: [ios, smoke]
---

# native-ios controls and relaunch

Build and install this fixture on the explicitly selected target first. Keep
crash and hang actions disarmed.

```goal
open ${{ device }} ${{ app }}
expect text 'Acme ready' within 20s
click switch 'Corrected mode'
expect switch 'Corrected mode' is on
scroll to button Reset
click button Reset
expect text 'Acme reset' within 10s
screenshot controls
relaunch
expect text 'Acme ready' within 20s
expect switch 'Corrected mode' is off
screenshot relaunched
close
```
