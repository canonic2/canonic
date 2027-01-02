# Save website logins

Save a login once under a short name such as `bank`. Testrun remembers the
site and where to find the password. The password stays in your password
manager, or in your system's credential store if you type it.

## Add a login

Run this in a terminal and answer the questions:

```sh
testrun credential add bank --site bank.example.com
```

Give the address of the page with the sign-in form, such as
`bank.example.com/login`. Testrun opens it in a Chrome window and finds the
form.

1. Choose where the password is. Testrun lists the password managers it finds
   on your computer. You can also type the password, which goes straight to
   Keychain on macOS, Credential Manager on Windows or the system keyring on
   Linux.
2. Pick the login. Testrun searches 1Password and Bitwarden for the site. For
   the other managers, enter the item's ID.
3. Type some text that the site shows only after you sign in, such as
   `Sign out`. Testrun looks for it to know that a sign-in worked.
4. Check the summary. It names the site, the item, that text and the parts that
   were found, such as a username and a password. It never shows their values.
5. Choose **Sign in and save**. Testrun signs in once in the window, and saves
   the login only if that works.

If the item was saved for another site, or your manager can't say which site it
is for, Testrun tells you and asks before using it. The login can only be used on the site you approved.

Any workflow you run with Testrun can use a saved login, including a workflow
that an agent wrote. To use one, see
[Sign in to a website](workflows.md#sign-in-to-a-website).

Testrun signs in on one page that has both the username and the password, or
only a password. It can't yet sign in where the password comes on a second
page, through another site such as "Sign in with Google", or with a code from a
text message. The site must also stay on the same address, so a sign-in on
`login.example.com` that continues on `www.example.com` isn't supported yet.
Some sites also refuse the browser without a window that
workflows use, even when the sign-in worked during setup.

A person has to answer these questions, so `credential add` stops with the
command to run when it has no terminal. There is no option for passing a
password, because other programs can read a command's arguments.

## Prepare your password manager

| Manager | Tool | Before you add a login |
| --- | --- | --- |
| 1Password | `op` | Turn on the command line integration under Settings > Developer |
| Bitwarden | `bw` | Sign in with `bw login`. Testrun asks for a session key from `bw unlock --raw` and keeps it in the credential store |
| LastPass | `lpass` | Sign in with `lpass login` |
| Dashlane | `dcli` | Sign in with `dcli sync` |
| Proton Pass | `pass-cli` | Sign in with its `login` command. You need the vault's share ID and the item ID |
| NordPass | `np` | Sign in to its command line tool |

The tool must be in a folder on your `PATH`. Passwords saved in Apple Passwords
or a browser can't be read by other programs. Save those again in a manager
above, or type them.

Locking Bitwarden ends its session key. Run `testrun credential add` with the
same name and keep the login as it is to enter a new key.

## Check, list and remove logins

```sh
testrun credential test bank
testrun credential list
testrun credential remove bank
```

`test` reads the login and reports which parts it found. It doesn't open the
site. `list` shows each login's site, its source and whether you can use it on
this computer. `remove` forgets the login and anything you typed for it. Your
password manager keeps its copy. Add `--yes` to remove without a question.

`test` and `remove` accept several names, such as `testrun credential test bank
shop`, and report each one. These three commands work in scripts, and accept
`--json`.

## Use the same logins on another computer

Testrun's settings folder holds the site and the item's ID for each login. It
holds no password. [Move the settings](storage.md) to a synced folder to share
them. On another computer, `list` shows those logins as
`not set up on this computer`. Run `testrun credential add` with the name to
review one and approve it there.

You also need to approve a login again after someone edits its settings file.
This keeps an edited file from sending your password to another site.

## Fix a login that fails

| Message | What to do |
| --- | --- |
| `isn't set up on this computer` | The login came from another computer, or your manager's tool moved. Run the command in the message and review it |
| `changed since you approved them` | Check the site in the review. If you didn't make the change, cancel and remove the login |
| `the sign-in form is on another address` | Add the login again with `--site` and the address in the message |
| `shows no form with one password field and a button` | Give the address of the page that has the form. Sign-ins that use several pages aren't supported yet |
| `does not show the saved sign-in form` | The site changed its page, or shows your text before signing in. Add the login again |
| `The site went to another address` | The site continues on another address after signing in. That isn't supported yet |
| `The site asks for a one-time code` | Add the code to the item if it's in 1Password. Otherwise use an account without one |
| The manager's tool failed | Sign in to the manager, unlock it and run `testrun credential test` again |
| `has no login with a username and password under that ID` | Check the item in your manager, then add the login again |
