---
use: [source]
args:
  node: node
tags: [terminal, smoke]
---

# Drive a terminal prompt

```goal
terminal --size 80x24 ${{ node }} main.mjs
wait text Contact: within 5s
type 'Ada Lovelace'
press Enter
wait text 'Hello Ada Lovelace' within 5s
screen contains 'Hello Ada Lovelace'
wait exit 0 within 5s
```
