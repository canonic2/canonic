---
args:
  engine: browser.chrome
  url:
tags: [web, smoke]
---

# Web framework controls

Materialize one framework from frameworks.json, start its local server and pass
its URL. Repeat with browser.chrome, browser.firefox and browser.webkit on a
supported host. This goal uses the same controls across all eleven variants.

```goal
open ${{ engine }} ${{ url }}
expect checkbox 'Corrected mode' is off
click checkbox 'Corrected mode'
expect checkbox 'Corrected mode' is on
click button 'Caught exception'
expect text 'exception:' within 5s
expect text 'ready'
click button 'Reset'
expect text 'Acme reset' within 5s
screenshot controls
close
```
