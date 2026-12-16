---
args:
  device:
  app: com.example.acme.rndiagnostics
tags: [mobile, smoke]
---

# react-native controls and relaunch

Build and install this fixture on the explicitly selected target first. Keep
crash, hang and kill actions disarmed. Expo and React Native require their
selected development server to remain running.

```goal
open ${{ device }} ${{ app }}
expect text 'Acme ready' within 20s
click switch 'Acme corrected mode'
expect switch 'Acme corrected mode' is on
scroll to button reset
click button reset
expect text 'reset:' within 10s
screenshot controls
relaunch
expect text 'Acme ready' within 20s
expect switch 'Acme corrected mode' is off
screenshot relaunched
close
```
