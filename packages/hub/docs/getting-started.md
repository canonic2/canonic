# Your first Hub workspace

Create a separate Git worktree for a coding task, then verify the checkout
and the goal Hub saved for it.

You’ll learn where Hub reads project configuration, what a new checkout
inherits from Git, and how to choose what to keep when you finish.

## Before you begin

- Use macOS with [Git 2.31 or newer](checkouts.md#git-compatibility).
- Choose a separate [supported Git project](checkouts.md#git-compatibility)
  with at least one commit. Use a project without Hub configuration or one
  configured for Git worktrees.
- The walkthrough uses `feature` for the workspace and its new branch. Pick
  another name if either is taken, and use it throughout.

## 1. Install Hub

Follow [Install Hub](installation.md), then check that your terminal can find
the installed command.

```sh
hub --version
```

## 2. Connect your agents if you use them

Open a terminal at the project root. For worktrees alone, skip to step 3.
To connect coding agents, run this once and review what Hub will publish.

```sh
hub setup
```

Hub saves the choice on this machine. Run `hub setup --select` to change
it. If you only want a starter file for services, use `hub init`.
See [Agent setup](agent-configuration.md) for custom integrations.

## 3. Create the workspace

In the same project directory, run:

```sh
hub workspace create feature --from HEAD --goal 'Verify the development setup'
```

Hub creates a worktree next to the project by default, records the workspace,
and saves its goal. `--from HEAD` selects the current committed revision.
The new checkout starts from that commit. Uncommitted changes stay in the
original checkout. Hub can copy selected ignored files when the project
has [configured a copy list](checkouts.md#copy-dependencies-and-local-files-into-new-workspaces).
Hub can recreate its default agent configuration in a new worktree even
before you commit it. Commit any custom project configuration first.
You can also add it directly in the new checkout. Creating a workspace starts
no agent or application service.
See [Checkouts](checkouts.md) for other starting points and custom checkout paths.

## 4. Verify the checkout and goal

Run these commands from the project directory:

```sh
hub workspace show -w feature
hub task show -w feature --section summary
```

The first reply gives you a folder to open. The second should show
**Verify the development setup** as the saved goal. Open the reported
folder and run `hub status` there. It should identify the original project
and the `feature` workspace.

## 5. Remove the example workspace

You can keep the checkout for [Run your first service](run-a-service.md).
When you’re done, return to the original project directory and run the
following.

```sh
hub workspace remove -w feature
```

Review what Hub will delete or keep before confirming. Run
`hub workspace list` and check that `feature` is absent from the list. The
removed workspace's task stays in its record. See
[Remove workspaces and reset data](workspaces.md#remove-workspaces-and-reset-data)
for the resources you can keep.

## Next steps

- [Plan the workspace task](task.md) with steps, checks, and evidence.
- [Run your first service](run-a-service.md) and find its local address.
- [Connect your coding agents](agent-configuration.md) with `hub setup`.
