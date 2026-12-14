// SPDX-License-Identifier: GPL-3.0-or-later

use std::{fs, path::Path};

fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    assert!(
        arguments
            .windows(2)
            .any(|pair| pair == ["-cleanBuild", "^\\QApp\\E$/^\\QDebug\\E$"])
    );
    let index = arguments
        .iter()
        .position(|argument| argument == "-import")
        .expect("import argument");
    let project = Path::new(&arguments[index + 1]);
    assert!(!project.join("Debug").exists());
    fs::create_dir(project.join("Debug")).expect("output folder");
    fs::write(project.join("Debug/App.elf"), "built image bytes").expect("image");
    fs::create_dir_all(project.join(".settings")).expect("settings folder");
    fs::write(
        project.join(".settings/language.settings.xml"),
        "<settings/>",
    )
    .expect("metadata");
    let project_name = if std::env::var("BKPT_ORIGINAL_FIXTURE_MODE").as_deref() == Ok("prefix") {
        "App_CM4"
    } else {
        "App"
    };
    println!("00:00:00 **** Build of configuration Debug for project {project_name} ****");
}
