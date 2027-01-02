//! Bundled iOS XCTest runner project sources packaged inside `canonic-driver-kit-ios`.
use crate::error::{Error, Result};
use std::path::Path;

/// Relative paths and contents of the bundled iOS XCTest runner project.
pub const FILES: &[(&str, &str)] = &[
    ("ConcreteTap.h", include_str!("../runner/ios/ConcreteTap.h")),
    ("ConcreteTap.m", include_str!("../runner/ios/ConcreteTap.m")),
    (
        "FocusedInput.h",
        include_str!("../runner/ios/FocusedInput.h"),
    ),
    (
        "FocusedInput.m",
        include_str!("../runner/ios/FocusedInput.m"),
    ),
    ("PointerPath.m", include_str!("../runner/ios/PointerPath.m")),
    (
        "RunnerInput.swift",
        include_str!("../runner/ios/RunnerInput.swift"),
    ),
    (
        "RunnerIssueCase.h",
        include_str!("../runner/ios/RunnerIssueCase.h"),
    ),
    (
        "RunnerIssueCase.m",
        include_str!("../runner/ios/RunnerIssueCase.m"),
    ),
    (
        "RunnerObservations.swift",
        include_str!("../runner/ios/RunnerObservations.swift"),
    ),
    (
        "RunnerPointer.swift",
        include_str!("../runner/ios/RunnerPointer.swift"),
    ),
    (
        "RunnerQuiescence.h",
        include_str!("../runner/ios/RunnerQuiescence.h"),
    ),
    (
        "RunnerQuiescence.m",
        include_str!("../runner/ios/RunnerQuiescence.m"),
    ),
    (
        "RunnerRequests.swift",
        include_str!("../runner/ios/RunnerRequests.swift"),
    ),
    (
        "RunnerScope.swift",
        include_str!("../runner/ios/RunnerScope.swift"),
    ),
    (
        "RunnerTransport.swift",
        include_str!("../runner/ios/RunnerTransport.swift"),
    ),
    (
        "TestrunRunner.xcodeproj/project.pbxproj",
        include_str!("../runner/ios/TestrunRunner.xcodeproj/project.pbxproj"),
    ),
    (
        "TestrunRunner.xcodeproj/xcshareddata/xcschemes/TestrunRunner.xcscheme",
        include_str!(
            "../runner/ios/TestrunRunner.xcodeproj/xcshareddata/xcschemes/TestrunRunner.xcscheme"
        ),
    ),
    (
        "TestrunRunnerTests.swift",
        include_str!("../runner/ios/TestrunRunnerTests.swift"),
    ),
];

/// Materialize the bundled XCTest runner project under `destination`.
pub fn write_to(destination: &Path) -> Result<()> {
    for (relative, contents) in FILES {
        let path = destination.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                Error::new(
                    "RUNNER_STAGE_FAILED",
                    format!(
                        "Cannot create runner directory {}: {error}",
                        parent.display()
                    ),
                )
            })?;
        }
        std::fs::write(&path, contents).map_err(|error| {
            Error::new(
                "RUNNER_STAGE_FAILED",
                format!("Cannot write runner file {}: {error}", path.display()),
            )
        })?;
    }
    Ok(())
}
