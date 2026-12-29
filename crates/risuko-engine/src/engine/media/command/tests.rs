use super::*;
use serde_json::json;

fn args(command: &Command) -> Vec<String> {
    command
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn download_args(version: &str, has_ffmpeg: bool, options: Value) -> Vec<String> {
    let options = options.as_object().unwrap().clone();
    let (command, _home) = download(&Download {
        url: "--exec=boom",
        dir: "/downloads",
        out: "",
        options: &options,
        version,
        has_ffmpeg,
        global_rate_limit: 2048,
    })
    .unwrap();
    args(&command)
}

fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == flag)?;
    args.get(at + 1).map(String::as_str)
}

#[test]
fn download_arguments_follow_the_options_and_the_link_comes_last() {
    let args = download_args(
        "2026.01.01",
        true,
        json!({ "max-tries": 3, "split": "40", "max-download-limit": "1K" }),
    );
    assert_eq!(&args[args.len() - 2..], ["--", "--exec=boom"]);
    assert_eq!(value_after(&args, "--encoding"), Some("utf-8"));
    assert_eq!(value_after(&args, "--retries"), Some("2"));
    assert_eq!(value_after(&args, "--concurrent-fragments"), Some("16"));
    assert_eq!(value_after(&args, "--limit-rate"), Some("1024"));
    assert_eq!(value_after(&args, "--merge-output-format"), Some("mp4"));
    assert_eq!(value_after(&args, "--format"), None);
    assert!(args.iter().any(|arg| arg == "--no-quiet"));
    assert!(args.iter().any(|arg| arg == "fragment:linear=0.5:2"));
}

#[test]
fn old_versions_and_a_missing_ffmpeg_get_no_unusable_arguments() {
    let args = download_args("2021.01.01", false, json!({ "max-tries": 0 }));
    for unknown in ["--no-quiet", "--retry-sleep", "--merge-output-format"] {
        assert!(!args.iter().any(|arg| arg == unknown), "{unknown}");
    }
    assert_eq!(value_after(&args, "--retries"), Some("infinite"));
    assert_eq!(value_after(&args, "--limit-rate"), Some("2048"));
    assert!(value_after(&args, "--format").unwrap().starts_with("best"));
}

#[test]
fn every_command_runs_in_an_empty_folder_of_its_own() {
    let options = Map::new();
    let (command, home) = info("https://youtu.be/x", &options).unwrap();
    let dir = command.as_std().get_current_dir().unwrap().to_path_buf();
    assert_eq!(dir, home.0);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    drop(home);
    assert!(!dir.exists());
}

fn work() -> std::io::Result<PathBuf> {
    Ok(PathBuf::from(if cfg!(windows) {
        r"C:\work"
    } else {
        "/work"
    }))
}

#[test]
fn the_output_template_puts_the_folder_in_front_of_a_relative_name() {
    let join = |base: &str, name: &str| Path::new(base).join(name).to_string_lossy().into_owned();
    let root = if cfg!(windows) { r"C:\dl" } else { "/dl" };
    let template = |dir: &str, out: &str| output_template(dir, out, work).unwrap();

    assert_eq!(template(root, ""), join(root, DEFAULT_OUTPUT));
    assert_eq!(template(root, "%(title)s.mp4"), join(root, "%(title)s.mp4"));
    let percent = format!("{root}%");
    assert_eq!(template(&percent, "a%"), join(&format!("{root}%%"), "a%"));
    let absolute = join(root, "a.mp4");
    assert_eq!(template("/elsewhere", &absolute), absolute);
    assert_eq!(template(root, "~/a.mp4"), "~/a.mp4");
    let relative = join(&work().unwrap().to_string_lossy(), "sub");
    assert_eq!(template("sub", "a.mp4"), join(&relative, "a.mp4"));
}
