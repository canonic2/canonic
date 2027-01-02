# Let people save logins

Enable the `setup` feature to give your command-line application a
`credential` command. People save a website login under a short name, from
their password manager or by typing it. Your application then asks for the
login by name.

## Add the command

`setup::Command` is a [clap](https://docs.rs/clap) subcommand. Add it to your
own commands and pass it to `setup::run`:

```rust
use canonic_connection_kit::setup::{self, App, Browser, Command, Saved};

const APP: App = App { name: "acme", service: "acme-logins" };

fn credential(
    command: Command,
    browser: &dyn Browser,
    terminal: bool,
) -> Result<(), setup::Error> {
    let saved = Saved::for_user(APP)?;
    let reply = setup::run(command, &saved, browser, terminal)?;
    println!("{}", reply.text());
    Ok(())
}
```

`name` selects your application's [per-user folders](../../storage-kit/docs/getting-started.md)
and appears in messages such as ``run `acme credential add bank` ``. `service`
names your entries in the system credential store. Choose one you use for
nothing else, and keep it the same in every release.

Set `terminal` to true only when a person can answer on standard input and
output. Without a terminal, `add` returns the command for a person to run. Each
`Reply` also serializes for structured output, and each `Error` has a stable
`code`. Neither ever holds a username or a password.

When `test` or `remove` names several logins, `Reply::Several` has an `Outcome`
for each one. Check its `failed` count to choose your exit status.

A `Reply::Page` holds the position after its last login in `next`. If your
application has its own cursor format, encode that position before you print it
and decode it again into `Command::List`.

## Supply the browser

`credential add` opens the sign-in page, and signs in once before it saves the
login. Implement two traits with the browser your application drives:

| Method | What to do |
| --- | --- |
| `Browser::open` | Open the address in a visible window with a new profile. Return the form's fields as CSS selectors, and the page's text |
| `Window::sign_in` | Sign in with the steps your application uses later. Take the password from the `Grant` with the principal `setup::PRINCIPAL`, and enter it only on `login.origin()`. Return what `shows` says afterwards |
| `Window::shows` | Return whether the page shows `login.signed_in()` and no longer shows the form. A person who is signed in can name other text when the first one doesn't appear. Return an error if the site continued on another origin |

Return `Error::SignIn` with a message for the person when something fails, and
never put a password in it. Close the window when its value is dropped. The
other commands don't open a window.

## Use a saved login

`Saved::ready` returns the login and a `Credential` that reads it. Bind it to
the login's own origin:

```rust
use canonic_connection_kit::{credentials::{Broker, Use}, setup::Saved};

fn bank(saved: &Saved) -> Result<Broker, Box<dyn std::error::Error>> {
    let (login, credential) = saved.ready("bank")?;
    let mut broker = Broker::new(saved.host());
    broker.bind("bank", credential, Use::SignIn { origin: login.origin() })?;
    Ok(broker)
}
```

Open `login.page()`, fill the fields in `login.form()`, and look for
`login.signed_in()` to know that it worked. Keep the broker and its grants in
trusted code, as [Named credentials](credentials.md) describes. A missing login
returns an error that names the command to run, so check every login before
starting work.

## Know what is stored where

| Place | Contents |
| --- | --- |
| Settings folder, `logins/NAME.json` | The sign-in page, its form fields, the text that shows a person is signed in, and the IDs that locate the item. People can [move it](https://github.com/canonic2/canonic/blob/main/packages/storage-kit/docs/moving-settings.md) to a synced folder. While that folder can't be reached, logins stay usable but can't be added or removed |
| System credential store | The approval for this computer, a typed username and password, and a Bitwarden session key |

The approval covers the exact settings a person reviewed and the path of the
password manager's tool. If the settings file changes or arrives from another
computer, `Saved::ready` refuses the login until the person reviews it again.
A `Credential` you already hold stops reading a typed password once the login
is replaced with other settings or removed.

A typed username and password must fit one entry of about 900 bytes together.

Programs running as the same user can ask the credential store for these
entries, and the system decides whether to allow it. Saved logins protect
against an edited settings file. They don't protect against a program that
already controls the user's account.
