---
use: [source]
args:
  node: node
tags: [mcp, smoke]
---

# MCP tool success and refusal

```goal
mcp ${{ node }} main.mjs
call greet '{"name":"Ada Lovelace"}'
result contains 'Hello Ada Lovelace'
call greet '{"name":""}'
result error tool
result contains 'Acme name is required'
```
