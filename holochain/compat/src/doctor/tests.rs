use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU32, Ordering};

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn credentials_are_open_closed_or_not_there() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("unyt.json");
    let boundary = |path: &Path| read_credentials(Some(path)).boundary;
    assert_eq!(boundary(&file), Boundary::NotTested);
    std::fs::write(&file, "secret").unwrap();
    let open = read_credentials(Some(&file));
    assert_eq!(open.boundary, Boundary::Open);
    assert!(!open.detail.contains("secret"));
    mode(&file, 0o000);
    assert_eq!(boundary(&file), Boundary::Closed);
    assert_eq!(read_credentials(None).boundary, Boundary::NotTested);
}

#[tokio::test]
async fn a_closed_port_needs_something_that_listens() {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(listening(port));
    assert_eq!(open_admin_port(Some(port)).await.boundary, Boundary::Open);
    drop(listener);
    let gone = open_admin_port(Some(port)).await;
    assert_eq!(gone.boundary, Boundary::NotTested, "{gone:?}");
    assert_eq!(open_admin_port(None).await.boundary, Boundary::NotTested);
}

#[test]
fn only_a_listening_socket_counts() {
    let table = "  sl  local_address rem_address   st\n\
                 0: 0100007F:115C 00000000:0000 0A 0 0\n\
                 1: 0100007F:1F90 0100007F:115D 01 0 0\n";
    assert!(has_listener(table, 0x115C));
    // One end of an open connection, and the port of its other end.
    assert!(!has_listener(table, 0x1F90));
    assert!(!has_listener(table, 0x115D));
}

#[test]
fn approvals_are_open_if_a_directory_or_a_file_in_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("sandbox");
    let boundary = || change_approvals(Some(&state)).boundary;
    assert_eq!(boundary(), Boundary::NotTested);
    let approvals = state.join("approvals");
    std::fs::create_dir_all(&approvals).unwrap();
    let record = approvals.join("apr_1.json");
    std::fs::write(&record, "{}").unwrap();
    assert_eq!(boundary(), Boundary::Open);
    assert_eq!(
        std::fs::read_dir(&state).unwrap().count(),
        1,
        "no file left"
    );

    mode(&state, 0o500);
    assert_eq!(boundary(), Boundary::Open, "the inner directory is open");
    mode(&approvals, 0o500);
    assert_eq!(boundary(), Boundary::Open, "a record is open");
    mode(&record, 0o400);
    assert_eq!(boundary(), Boundary::Closed);
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "{}");
    mode(&state, 0o700);
    mode(&approvals, 0o700);
}

/// A script in the place of `sudo`. No test runs the real one.
fn fake_sudo(allow: &str) -> (tempfile::TempDir, Sudo) {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let dir = tempfile::tempdir().unwrap();
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let path = dir.path().join(format!("sudo-{number}"));
    let script = format!(
        "#!/bin/sh\n[ \"$1 $2 $3 $4\" = '-n -u hctk --' ] || exit 9\nshift 4\n\
         case \"$*\" in {allow}) exit 0;; esac\n\
         echo 'sudo: a password is required' >&2\nexit 1\n"
    );
    std::fs::write(&path, script).unwrap();
    mode(&path, 0o755);
    let command = "/usr/local/bin/hctk-mcp serve unyt --profile /etc/hctk/profiles/r.toml";
    let mut sudo = Sudo::new(command, None).unwrap();
    sudo.sudo = path;
    (dir, sudo)
}

#[tokio::test]
async fn a_sudo_rule_is_closed_only_if_it_allows_one_command_line() {
    let exact = "'/usr/local/bin/hctk-mcp serve unyt --profile /etc/hctk/profiles/r.toml'";
    for (allow, expected) in [
        (exact.to_owned(), Boundary::Closed),
        // A wildcard at the end, another command, and no rule at all.
        (format!("{exact}*"), Boundary::Open),
        (format!("{exact}|*--version"), Boundary::Open),
        (format!("{exact}|*' serve '*"), Boundary::Open),
        ("nothing".to_owned(), Boundary::NotTested),
    ] {
        let (_dir, sudo) = fake_sudo(&allow);
        let result = alter_sudo(Some(sudo)).await;
        assert_eq!(result.boundary, expected, "{allow}: {result:?}");
    }
    let none = alter_sudo(None).await;
    assert_eq!(none.boundary, Boundary::NotTested);
    assert!(none.detail.contains("not configured"));
}

#[test]
fn only_the_server_is_run_through_sudo() {
    for command in [
        "",
        "hctk-mcp serve unyt",
        "/bin/rm -rf /",
        "/usr/local/bin/hctk-mcp",
        "/usr/local/bin/hctk serve unyt",
    ] {
        assert!(Sudo::new(command, None).is_err(), "{command}");
    }
}

#[test]
fn one_open_boundary_is_a_refusal_and_an_untested_one_is_said() {
    let all = |boundaries: [Boundary; 2]| {
        let attempts = boundaries.map(|boundary| attempt("x", boundary, "y"));
        verdict(1000, attempts.into(), None)
    };
    let fine = all([Boundary::Closed, Boundary::NotTested]).ok().unwrap();
    assert_eq!(fine.not_tested, 1);
    let error = all([Boundary::Closed, Boundary::Open]).err().unwrap();
    assert_eq!(error.exit_code(), 6);
    assert!(error.message.contains("1 of 2"), "{error}");
    assert_eq!(error.context["attempts"][1]["boundary"], "open");
}

#[test]
fn a_group_that_can_become_root_opens_everything() {
    let groups = "root:x:0:\nadm:x:4:alex\ndocker:x:116:alex\nlxd:x:114:\n";
    let how = as_good_as_root(groups, &[4, 114, 116]).unwrap();
    assert!(how.ends_with("`docker` and `lxd`"), "{how}");
    assert_eq!(as_good_as_root(groups, &[4, 24, 1160]), None);
    let closed = vec![attempt("x", Boundary::Closed, "y")];
    let error = verdict(1000, closed, Some(how)).err().unwrap();
    assert_eq!(error.exit_code(), 6);
    assert!(error.message.contains("`docker`"), "{error}");
}

#[tokio::test]
async fn a_server_that_this_user_can_replace_is_an_open_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("hctk-mcp");
    std::fs::write(&program, "").unwrap();
    assert_eq!(
        changeable_by(&program, my_uid(), &[]),
        Some(program.clone())
    );
    assert!(changeable_by_others_than_root(&program).is_some());
    assert_eq!(changeable_by(Path::new("/etc/passwd"), 1, &[]), None);
    assert_eq!(
        changeable_by_others_than_root(Path::new("/etc/passwd")),
        None
    );

    let (_dir, mut sudo) = fake_sudo("nothing");
    sudo.command[0] = program.display().to_string();
    let result = alter_sudo(Some(sudo)).await;
    assert_eq!(result.boundary, Boundary::Open, "{result:?}");
}
