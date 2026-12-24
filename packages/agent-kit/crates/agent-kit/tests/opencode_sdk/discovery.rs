use super::*;
use canonic_agent_kit::opencode::{
    api::{project::Migration, services::Providers},
    config::Settings,
};

// Translate only the synthetic remote to the adjacent private fixture.
// Git can use the file transport here. Seatbelt denies outgoing traffic.
pub(in super::super) fn seed(root: &Path, command: impl Fn() -> Command) {
    let dir = root.join("reference-source");
    std::fs::create_dir(&dir).unwrap();
    let git = |args: &[&str]| {
        let status = command()
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Example",
                "-c",
                "user.email=fixture@example.com",
            ])
            .args(args)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "prepare reference");
    };
    git(&["init", "-b", "primary"]);
    let path = dir.join("notes.txt");
    std::fs::write(&path, "primary").unwrap();
    git(&["add", "notes.txt"]);
    git(&["commit", "-m", "primary"]);
    git(&["switch", "-c", "release"]);
    std::fs::write(path, "release").unwrap();
    git(&["commit", "-am", "release"]);
    git(&["switch", "primary"]);
    let uri = url::Url::from_file_path(&dir).unwrap();
    let rules = format!("[url \"{uri}\"]\n\tinsteadOf = https://example.invalid/reference.git\n");
    std::fs::write(root.join("reference.config"), rules).unwrap();
}

impl Project<'_> {
    pub(super) async fn discovery(&mut self, directory: &Path) {
        let empty = json!({});
        let settings = Settings::resolve([]).unwrap();
        let usable = settings.policies();
        let providers =
            Providers::from_data(self.data("websearch.providers", &empty).await).unwrap();
        let query = providers
            .prepare("fixture.search", "sample term", usable)
            .unwrap();
        let response = self.data("websearch.query", query.input()).await;
        let reply = query.confirm(response).unwrap();
        assert!(
            reply["results"]
                == json!([{"url":"https://example.invalid/result","title":"Sample",
            "content":"sample term","time":{"published":123}}])
        );

        let references = self.data("reference.list", &empty).await;
        let rows = references.as_array().unwrap();
        let named = |name: &str| {
            rows.iter()
                .find(|r| r["name"] == name)
                .expect("named reference")
        };
        let local = named("notes");
        assert!(local["source"] == json!({"type":"local","path":directory.join("docs")}));
        assert!(local["path"] == local["source"]["path"]);
        let git = named("upstream");
        assert!(
            git["source"]
                == json!({"type":"git","repository":"https://example.invalid/reference.git","branch":"release"})
        );
        // Registration returns before the background clone finishes.
        let checkout = Path::new(git["path"].as_str().unwrap());
        assert!(
            checkout.starts_with(directory.parent().unwrap())
                && checkout.ends_with("example.invalid/reference@release")
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let contents =
                    std::fs::read_to_string(checkout.join("notes.txt")).unwrap_or_default();
                let head = std::fs::read_to_string(checkout.join(".git/HEAD")).unwrap_or_default();
                if contents == "release" && head.trim() == "ref: refs/heads/release" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("materialize the selected reference branch");
        assert!(
            self.data("experimental.usage.limits", &empty)
                .await
                .is_null()
        );
        let Output::Json(status) = offline_request(
            self.host,
            "experimental.migration.v1.status",
            Input::Omitted,
        )
        .await
        else {
            panic!("migration")
        };
        assert!(matches!(
            Migration::inspect(&status).unwrap(),
            Migration::Completed
        ));
    }
}
