use super::*;
use serde_json::json;

fn login(page: &str) -> Login {
    serde_json::from_value(json!({
        "version": 1,
        "page": page,
        "form": {
            "username": "input[name=\"user\"]",
            "password": "input[type=\"password\"][name=\"password\"]",
            "submit": "button[name=\"continue\"]",
        },
        "signed_in": "Sign out",
        "source": {"kind": "typed", "username": true},
    }))
    .unwrap()
}

#[test]
fn a_saved_login_gives_steps_that_the_browser_accepts() {
    let login = login("https://bank.example/in");
    let steps = journey(&login);
    steps.validate().unwrap();
    assert_eq!(steps.origin, "https://bank.example");
    let selector = steps.signed_in.selector().unwrap();
    assert!(selector.contains("\"Sign out\"i"), "{selector}");
}

/// Signs in to a local site in a visible and then in a headless browser, with
/// a made-up password manager. Set `TESTRUN_BROWSER_ROOT` to a browser cache.
#[cfg(all(unix, feature = "acceptance-browser-lifecycle"))]
mod live {
    use super::*;
    use crate::browser::{
        contract::Engine,
        page::{Load, Navigation},
    };
    use crate::goal::run::browser_session::Browsers;
    use axum::{
        Form, Router,
        http::{HeaderMap, header},
        response::{AppendHeaders, Html, IntoResponse, Redirect, Response},
        routing::get,
    };
    use canonic_connection_kit::{
        credentials::Credential,
        providers::Host,
        setup::{Browser as _, PRINCIPAL as SETUP},
    };
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

    struct Home(PathBuf);

    impl Host for Home {
        fn home(&self, _: &str) -> Option<PathBuf> {
            Some(self.0.clone())
        }
    }

    /// The form arrives after the page has loaded, as many sites do it. It is
    /// among fields and buttons that a person wouldn't sign in with.
    const SIGN_IN: &str = r#"<h1>Acme Bank</h1>
<form><input name="search"><button>Search</button></form>
<main></main><script>
setTimeout(() => {
  document.querySelector('main').innerHTML = `<form method="post">
    <label>User <input name="user" autocomplete="username"></label>
    <label>Branch <input name="branch"></label>
    <input name="website" style="position:absolute;left:-9999px">
    <input name="company" style="opacity:0">
    <label>Password <input name="password" type="password"></label>
    <button type="button">Show</button>
    <button>Help</button>
    <button type="submit" name="continue">Continue</button>
  </form>`;
  if (location.search) document.querySelector('main').append('Wrong password');
}, 300);
</script>"#;

    #[derive(serde::Deserialize)]
    struct Fields {
        user: String,
        password: String,
    }

    async fn submit(Form(fields): Form<Fields>) -> Response {
        if (fields.user.as_str(), fields.password.as_str()) != ("ada", "private-fixture") {
            return Redirect::to("/in?failed").into_response();
        }
        let cookie = AppendHeaders([(header::SET_COOKIE, "session=ada; Path=/")]);
        (cookie, Redirect::to("/home")).into_response()
    }

    async fn home(headers: HeaderMap) -> Response {
        let cookie = headers.get(header::COOKIE);
        if cookie.is_none_or(|cookie| cookie != "session=ada") {
            return Redirect::to("/in").into_response();
        }
        Html("<nav>Sign out</nav><p>Balance</p><footer>Sign out</footer>").into_response()
    }

    fn recognized_by(login: &Login, text: &str) -> Login {
        let mut settings = serde_json::to_value(login).unwrap();
        settings["signed_in"] = text.into();
        serde_json::from_value(settings).unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[allow(
        clippy::too_many_lines,
        reason = "one sign-in from setup to a workflow"
    )]
    async fn a_login_that_worked_in_the_window_works_in_a_workflow() {
        crate::drivers::configure_drivers().unwrap();
        let app = Router::new()
            .route("/in", get(|| async { Html(SIGN_IN) }).post(submit))
            .route("/home", get(home));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let op = dir.path().join("op");
        let script = "#!/bin/sh\ncase \"$*\" in *username*) printf ada ;; *) printf private-fixture ;; esac\n";
        fs::write(&op, script).unwrap();
        fs::set_permissions(&op, fs::Permissions::from_mode(0o700)).unwrap();
        let read = |field: &str| {
            json!({"kind": "1password-cli", "account": "acme", "executable": op,
                "reference": format!("op://vault/bank/{field}")})
        };
        let credential: Credential = serde_json::from_value(json!({
            "type": "login", "username": read("username"), "password": read("password"),
        }))
        .unwrap();
        let login = login(&format!("{site}/in"));
        let origin = login.origin();
        let mut broker = Broker::new(Arc::new(Home(dir.path().to_owned())));
        broker
            .bind("bank", credential, Use::SignIn { origin })
            .unwrap();
        let logins = Logins {
            broker,
            logins: [("bank".to_owned(), login)].into(),
        };
        let login = &logins.logins["bank"];
        let end = Instant::now() + Duration::from_secs(300);

        let mut page = Windows.open(login.page()).unwrap();
        assert_eq!(&page.form, login.form());
        assert!(page.text.contains("Acme Bank") && !page.text.contains("Sign out"));
        let grant = logins.broker.delegate("bank", SETUP, end).unwrap();
        // The site refuses the login, and its message is next to the form.
        fs::write(&op, "#!/bin/sh\nprintf wrong-fixture\n").unwrap();
        let refused = recognized_by(login, "Wrong password");
        assert!(!page.window.sign_in(&refused, grant.clone()).unwrap());
        fs::write(&op, script).unwrap();
        assert!(page.window.sign_in(login, grant).unwrap());
        assert!(page.window.shows(&recognized_by(login, "balance")).unwrap());
        assert!(!page.window.shows(&recognized_by(login, "Log out")).unwrap());
        drop(page);

        let (sender, password) = std::sync::mpsc::channel();
        let withhold = move |value: &str| sender.send(value.to_owned()).unwrap();
        let (_, request) = logins.request("bank", end, withhold).unwrap();
        let mut session: Browsers<crate::drivers::Browser> = Browsers::default();
        let wait = Duration::from_secs(30);
        sign_in::enter(
            &mut session,
            "bank",
            request,
            Engine::Chrome,
            dir.path(),
            end,
        )
        .await
        .unwrap();
        assert_eq!(password.recv().unwrap(), "private-fixture");
        assert_eq!(session.url().await.as_deref(), Some("about:blank"));
        let home = Navigation::Goto {
            url: format!("{site}/home"),
            wait_until: Load::Load,
        };
        session.navigate(home, wait).await.unwrap();
        assert_eq!(session.url().await, Some(format!("{site}/home")));
        session.close().await.unwrap();
    }
}
