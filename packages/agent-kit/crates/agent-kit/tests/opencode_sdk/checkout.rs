use super::super::inventory::read;
use super::*;
use canonic_agent_kit::opencode::{
    api::project::{Comparison, Untracked, View, Worktrees},
    sdk::directory::Change,
};
use std::num::NonZeroUsize;

impl Project<'_> {
    async fn change_directory(&mut self, directory: &Path, change: Change<'_>) {
        let ticket = self
            .scope
            .change(self.host, change, &Headers::new())
            .await
            .unwrap();
        assert!(
            result(self.host, &ticket).await == Poll::Complete(Output::Undefined),
            "directory change"
        );
        let key = json!({"location":{"directory":directory}});
        let info = read(self.host, "location.get", &key).await;
        self.scope = Directory::bind(self.host, directory.to_str().unwrap(), info).unwrap();
    }

    async fn vcs(&mut self, view: View<'_>) -> Value {
        let (op, input) = view.operation();
        self.data(op, &input).await
    }

    async fn revisions(&mut self, directory: &Path) {
        // Provider activation schedules an asynchronous refresh of the
        // cached branch, even after location discovery has returned.
        let info = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state = self.vcs(View::Info).await;
                if state["branch"]["current"].is_string() {
                    break state;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("Git provider refresh");
        assert!(info["provider"] == "git");
        let branch = info["branch"]["current"]
            .as_str()
            .expect("committed branch");
        let refs = self
            .vcs(View::Branches {
                search: Some(branch),
                limit: NonZeroUsize::new(5),
            })
            .await;
        assert!(refs.as_array().unwrap().iter().any(|item| item == branch));
        let base = self.vcs(View::Base).await;
        assert!(base.is_null() || base["ref"].is_string());
        let path = "example.txt";
        std::fs::write(directory.join(path), "fixture\n").unwrap();
        let status = self.vcs(View::Status).await;
        assert!(
            status
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["file"] == path && s["status"] == "added")
        );
        for mode in [
            Comparison::Working,
            Comparison::Branch,
            Comparison::Committed,
        ] {
            let diff = self
                .vcs(View::Diff {
                    mode,
                    base: (mode != Comparison::Working).then_some(branch),
                    context: Some(2),
                    untracked: Some(Untracked::Files),
                })
                .await;
            let file = diff.as_array().unwrap().iter().find(|d| d["file"] == path);
            if mode == Comparison::Committed {
                assert!(file.is_none(), "uncommitted file");
            } else {
                assert!(
                    file.unwrap()["patch"]
                        .as_str()
                        .unwrap()
                        .contains("+fixture")
                );
            }
        }
    }

    async fn create_and_remove(&mut self, directory: &Path) {
        let parent = directory.parent().unwrap().join("checkouts");
        let taken = parent.join("example");
        std::fs::create_dir_all(&taken).unwrap();
        std::fs::write(taken.join("unrelated"), "preserve").unwrap();
        let trees = Worktrees::bind(self.scope.project()).unwrap();
        let creation = trees
            .create(json!({"name":"example","directory":parent,"from":directory}))
            .unwrap();
        let reply = read(self.host, "worktree.create", creation.input()).await;
        let target = creation.confirm(&reply).unwrap();
        let expected = parent.join("example-2");
        assert!(Path::new(&target) == expected && expected.join(".git").is_file());
        let key = trees.key();
        assert!(offline_call(self.host, "worktree.refresh", &key).await == Output::Undefined);
        let list = read(self.host, "worktree.list", &key).await;
        let selected = list
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["directory"] == target)
            .unwrap();
        assert!(selected["strategy"] == "git");
        let fresh = read(self.host, "worktree.list", &key).await;
        let args = trees
            .remove(selected, fresh.as_array().unwrap(), false)
            .unwrap();
        assert!(offline_call(self.host, "worktree.remove", &args).await == Output::Undefined);
        let fresh = read(self.host, "worktree.list", &key).await;
        assert!(
            fresh
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["directory"] != target)
        );
        assert!(!expected.exists() && directory.join(".git").is_dir());
        assert_eq!(
            std::fs::read_to_string(taken.join("unrelated")).unwrap(),
            "preserve"
        );
    }

    pub(super) async fn checkout(&mut self, directory: &Path) {
        assert!(!directory.join(".git").exists());
        self.change_directory(directory, Change::Initialize("git"))
            .await;
        assert!(directory.join(".git").is_dir());
        let seed = self
            .run_command(
                directory,
                concat!(
                    "/usr/bin/git -c user.name=Example ",
                    "-c user.email=fixture@example.com commit --allow-empty -m initial"
                ),
            )
            .await;
        self.empty("shell.remove", &seed).await;
        let Output::Json(loaded) =
            offline_request(self.host, "debug.location.list", Input::Omitted).await
        else {
            panic!("loaded directories")
        };
        assert!(
            loaded
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["directory"] == json!(directory))
        );
        self.change_directory(directory, Change::Evict).await;
        self.revisions(directory).await;
        self.create_and_remove(directory).await;
    }
}
