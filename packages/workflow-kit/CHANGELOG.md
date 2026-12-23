# Workflow Kit changelog

## 0.1.0

- Use `canonic-workflow-kit` or depend directly on
  `canonic-workflow-kit-core` and `canonic-workflow-kit-scripts`.
- Parse version 1 YAML and check references, input types, capabilities and
  targets across all branches before dispatch.
- Run conditions, loops, parallel branches and local calls with typed
  results, approval receipts, deadlines and bounded retries.
- Prepare Node.js and Python scripts with separate data inputs. The host
  chooses how to run commands, connect to services and handle cancellation.
