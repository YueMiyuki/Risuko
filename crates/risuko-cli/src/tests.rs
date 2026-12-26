use super::*;

fn parse(args: &[&str]) -> Command {
    let argv = std::iter::once(&"risuko").chain(args);
    Cli::try_parse_from(argv)
        .unwrap_or_else(|e| panic!("{args:?}: {e}"))
        .command
}

#[test]
fn download_takes_every_flag() {
    let Command::Task(TaskCommand::Download(args)) = parse(&[
        "download",
        "-t",
        "4",
        "-d",
        "/tmp/d",
        "-o",
        "f.bin",
        "-H",
        "A: 1",
        "--header",
        "B: 2",
        "--user-agent",
        "UA",
        "--proxy",
        "http://p:8080",
        "--referer",
        "http://r/",
        "--cookie",
        "c=1",
        "--youtube-format",
        "best",
        "--ytdlp",
        "--doh-url",
        "https://dns.example/q",
        "--doh-bootstrap",
        "1.1.1.1",
        "--seed-ratio",
        "1.5",
        "--seed-time",
        "30",
        "--rpc-port",
        "7000",
        "--rpc-secret",
        "s",
        "--json",
        "http://a/f",
        "http://b/f",
    ]) else {
        panic!("not download");
    };
    assert_eq!(args.urls, ["http://a/f", "http://b/f"]);
    assert_eq!(args.threads, Some(4));
    assert_eq!(args.headers, ["A: 1", "B: 2"]);
    assert_eq!(args.media_format.as_deref(), Some("best"));
    assert_eq!(args.seed_time, Some(30));
    assert_eq!(args.rpc.rpc_port, 7000);
    assert_eq!(args.rpc.rpc_secret.as_deref(), Some("s"));
    assert!(args.json && args.force_ytdlp);
}

#[test]
fn commands_on_tasks_take_their_arguments() {
    let Command::Task(TaskCommand::Status(args)) = parse(&["status", "--gid", "abc", "--json"])
    else {
        panic!("not status");
    };
    assert_eq!(args.gid.as_deref(), Some("abc"));
    assert_eq!(args.rpc.rpc_port, 16800);
    let Command::Task(TaskCommand::Remove(args)) = parse(&["remove", "a", "b"]) else {
        panic!("not remove");
    };
    assert_eq!(args.gids, ["a", "b"]);
    let Command::Serve(args) = parse(&["serve", "--rpc-port", "7000", "-v"]) else {
        panic!("not serve");
    };
    assert!(args.verbose);
    for bad in [
        &["download"][..],
        &["remove"],
        &["pause"],
        &["resume", "a", "b"],
    ] {
        let argv = std::iter::once(&"risuko").chain(bad);
        assert!(Cli::try_parse_from(argv).is_err(), "{bad:?}");
    }
}
