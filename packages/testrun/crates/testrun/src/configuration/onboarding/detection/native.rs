//! Conventional debug recipes from static files. Discovery never runs a builder.
use super::*;

// Reject symlinks at every component, including intermediate platform directories.
pub(super) fn file(root: &Path, relative: &str) -> bool {
    let mut path = root.to_owned();
    let mut parts = Path::new(relative).components().peekable();
    while let Some(std::path::Component::Normal(part)) = parts.next() {
        path.push(part);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        if parts.peek().is_none() {
            return meta.is_file();
        }
        if !meta.is_dir() {
            return false;
        }
    }
    false
}

impl Candidate {
    pub(super) fn is_app_module(&self, root: &Path) -> bool {
        let path = Path::new(&self.path);
        if self.kind != "android-studio" || !path.ends_with("app") {
            return false;
        }
        let parent = root.join(path.parent().unwrap());
        file(&parent, "app/src/main/AndroidManifest.xml")
            && (file(&parent, "gradlew") || file(&parent, "gradlew.bat"))
            && !file(&parent, "app/gradlew")
            && !file(&parent, "app/gradlew.bat")
    }
}

impl Scan {
    pub(super) fn suggest_builds(
        &mut self,
        path: &Path,
        names: &BTreeSet<String>,
        app: &mut Candidate,
    ) {
        match app.kind.as_str() {
            "flutter" if file(path, "lib/main.dart") => {
                for platform in &app.platforms {
                    if matches!(platform.as_str(), "ios" | "android") {
                        app.builds.insert(
                            platform.clone(),
                            json!({"builder":"flutter","flutter":{"mode":"debug"}}),
                        );
                    }
                }
            }
            "android-studio" if self.android_app(path) => {
                app.builds.insert(
                    "android".into(),
                    json!({"builder":"gradle","gradle":{"tasks":[":app:assembleDebug"]}}),
                );
            }
            "react-native"
                if app.platforms.iter().any(|p| p == "android")
                    && self.android_app(&path.join("android")) =>
            {
                app.builds.insert(
                    "android".into(),
                    json!({"builder":"react-native","react-native":{"variant":"debug"}}),
                );
            }
            "xcode" => {
                if let Some(build) = self.xcode_app(path, names) {
                    app.platforms.push("ios".into());
                    app.builds.insert("ios".into(), build);
                }
            }
            _ => {}
        }
    }

    fn android_app(&mut self, path: &Path) -> bool {
        if !(file(path, "gradlew") || file(path, "gradlew.bat"))
            || !file(path, "app/src/main/AndroidManifest.xml")
        {
            return false;
        }
        let mut scripts = ["app/build.gradle", "app/build.gradle.kts"]
            .into_iter()
            .filter(|name| file(path, name));
        let Some(script) = scripts.next() else {
            return false;
        };
        scripts.next().is_none()
            && self.manifest(&path.join(script)).is_some_and(|source| {
                source.contains("com.android.application") && !source.contains("productFlavors")
            })
    }

    fn xcode_app(&mut self, root: &Path, names: &BTreeSet<String>) -> Option<Value> {
        let mut containers = names
            .iter()
            .filter(|n| n.ends_with(".xcodeproj") || n.ends_with(".xcworkspace"));
        let project = containers.next()?;
        if containers.next().is_some() || !project.ends_with(".xcodeproj") {
            return None;
        }
        let pbx = format!("{project}/project.pbxproj");
        if !file(root, &pbx) || crate::configuration::path(project).is_err() {
            return None;
        }
        let source = self.manifest(&root.join(pbx))?;
        if !source.contains("SDKROOT = iphoneos;")
            || source.contains("SDKROOT = macosx;")
            || !source.contains("com.apple.product-type.application")
        {
            return None;
        }
        let shared = format!("{project}/xcshareddata/xcschemes");
        // Only inspect a conventional shared scheme matching the project name.
        let scheme = project.strip_suffix(".xcodeproj")?;
        crate::configuration::named(scheme).ok()?;
        let relative = format!("{shared}/{scheme}.xcscheme");
        if !file(root, &relative) {
            return None;
        }
        for (index, entry) in fs::read_dir(root.join(shared)).ok()?.enumerate() {
            if index >= 128 {
                return None;
            }
            let name = entry.ok()?.file_name();
            if name.to_str()?.ends_with(".xcscheme")
                && name != format!("{scheme}.xcscheme").as_str()
            {
                return None;
            }
        }
        let xml = self.manifest(&root.join(relative))?;
        if !xml.contains(".app\"") || !xml.contains("\"Debug\"") {
            return None;
        }
        Some(
            json!({"builder":"xcode","xcode":{"project":project,"scheme":scheme,"configuration":"Debug"}}),
        )
    }
}
