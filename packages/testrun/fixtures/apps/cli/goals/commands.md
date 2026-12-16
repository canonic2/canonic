---
use: [source]
args:
  node: node
tags: [cli, smoke]
---

# CLI output, files and failure

```goal
run ${{ node }} main.mjs --help
stdout contains 'Acme CLI:'
run ${{ node }} main.mjs greet 'Ada Lovelace'
stdout contains 'Hello Ada Lovelace'
run ${{ node }} main.mjs write contact.txt 'Acme contact'
file contact.txt == expected.txt
run ${{ node }} main.mjs fail
exit 2
stderr contains 'Acme requested failure'
```

```text file=expected.txt
Acme contact
```
