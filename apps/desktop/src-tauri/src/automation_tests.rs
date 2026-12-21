use super::*;
use std::net::Shutdown;
use std::sync::atomic::AtomicUsize;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
    state: Arc<BridgeState>,
}

#[test]
fn accepted_connection_waits_for_a_delayed_request() {
    let fixture = Fixture::new();
    fixture.ready();
    let server = Server::bind(fixture.state.clone(), fixture.dispatcher(), &fixture.root).unwrap();
    let mut stream = UnixStream::connect(&server.path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    thread::sleep(Duration::from_millis(100));
    stream.write_all(b"{\"command\":\"inspect\"}\n").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["ok"], true);
}

#[test]
fn accepted_connection_delivers_a_large_reply_to_a_delayed_reader() {
    let fixture = Fixture::new();
    fixture.ready();
    let weak = Arc::downgrade(&fixture.state);
    let dispatch: Dispatcher = Arc::new(move |message| {
        weak.upgrade().unwrap().reply(
            message.id,
            json!({"ok":true,"result":{"label":"x".repeat(64 * 1024)}}),
        )
    });
    let server = Server::bind(fixture.state.clone(), dispatch, &fixture.root).unwrap();
    let mut stream = UnixStream::connect(&server.path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    stream.write_all(b"{\"command\":\"inspect\"}\n").unwrap();
    thread::sleep(Duration::from_millis(100));
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        response["result"]["label"].as_str().unwrap().len(),
        64 * 1024
    );
}

#[test]
fn shutdown_cancels_a_waiting_ui_reply() {
    let fixture = Fixture::new();
    fixture.ready();
    let (sent, received) = mpsc::channel();
    let dispatch: Dispatcher = Arc::new(move |message| {
        sent.send(message.id).unwrap();
        Ok(())
    });
    let state = fixture.state.clone();
    let worker = thread::spawn(move || state.request(Request::Inspect, &dispatch, UI_TIMEOUT));
    received.recv_timeout(Duration::from_secs(1)).unwrap();
    fixture.state.stop();
    assert_eq!(worker.join().unwrap()["error"], "Automation bridge stopped");
    assert!(fixture.state.pending.lock().unwrap().is_empty());
}

#[test]
fn a_client_without_a_newline_times_out_without_dispatching() {
    let fixture = Fixture::new();
    fixture.ready();
    let (mut server, mut client) = UnixStream::pair().unwrap();
    let state = fixture.state.clone();
    let dispatch: Dispatcher = Arc::new(|_| panic!("An incomplete request reached the UI"));
    let worker = thread::spawn(move || serve(&mut server, &state, &dispatch));
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    client.write_all(b"{").unwrap();
    let mut line = String::new();
    BufReader::new(client).read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["error"], "Request read timed out or failed");
    worker.join().unwrap();
}
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(format!(
            "/tmp/bua{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        Self {
            root,
            state: Arc::new(BridgeState::new(true)),
        }
    }
    fn dispatcher(&self) -> Dispatcher {
        let state = Arc::downgrade(&self.state);
        Arc::new(move |request| {
            state.upgrade().unwrap().reply(
                request.id,
                json!({"ok":true,"result":{"command":request.request}}),
            )
        })
    }
    fn ready(&self) {
        self.state.ready.store(true, Ordering::SeqCst);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn exchange(path: &Path, bytes: &[u8]) -> Value {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    stream.write_all(bytes).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn protocol_accepts_only_reviewed_discovery_commands() {
    for value in [
        json!({"command":"inspect"}),
        json!({"command":"open_import"}),
        json!({"command":"set_kind","kind":"local"}),
        json!({"command":"set_kind","kind":"remote"}),
        json!({"command":"set_host","host":"dev@example.test:2222"}),
        json!({"command":"discover"}),
    ] {
        assert!(
            parse_request(format!("{value}\n").as_bytes()).is_ok(),
            "{value}"
        );
    }
    for value in [
        json!({"command":"import"}),
        json!({"command":"kill"}),
        json!({"command":"input","data":"hello"}),
        json!({"command":"eval","js":"bad"}),
        json!({"command":"inspect","password":"not-read"}),
        json!({"command":"set_kind","kind":"other"}),
        json!({"command":"set_host","host":"bad;command"}),
        json!({"command":"set_host","host":"bad\nhost"}),
        json!({"command":"discover","selector":"#f-ok"}),
    ] {
        assert!(
            parse_request(format!("{value}\n").as_bytes()).is_err(),
            "{value}"
        );
    }
    assert!(parse_request(b"{}\n").is_err());
    assert!(parse_request(b"{broken\n").is_err());
    assert!(parse_request(b"{\"command\":\"inspect\"}").is_err());
    assert!(parse_request(&vec![b'x'; REQUEST_CAP + 1]).is_err());
}

#[test]
fn explicit_opt_in_is_required_and_fixtures_cannot_enable_it() {
    assert!(!enabled_for(None, false));
    assert!(!enabled_for(Some("true"), false));
    assert!(!enabled_for(Some("1"), true));
    assert!(enabled_for(Some("1"), false));
    let fixture = Fixture::new();
    let disabled = Arc::new(BridgeState::new(false));
    assert!(Server::bind(disabled, fixture.dispatcher(), &fixture.root).is_err());
    assert!(!fixture.root.exists());
}

#[test]
fn socket_is_private_and_round_trips_through_typed_dispatch() {
    let fixture = Fixture::new();
    fixture.ready();
    let server = Server::bind(fixture.state.clone(), fixture.dispatcher(), &fixture.root).unwrap();
    assert_eq!(
        fs::metadata(&fixture.root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&server.path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let response = exchange(&server.path, b"{\"command\":\"inspect\"}\n");
    assert_eq!(
        response,
        json!({"ok":true,"result":{"command":{"command":"inspect"}}})
    );
    assert!(fixture.state.pending.lock().unwrap().is_empty());
    let path = server.path.clone();
    drop(server);
    assert!(!path.exists());
}

#[test]
fn invalid_requests_never_reach_the_ui() {
    let fixture = Fixture::new();
    fixture.ready();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let dispatch: Dispatcher = Arc::new(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    let server = Server::bind(fixture.state.clone(), dispatch, &fixture.root).unwrap();
    assert_eq!(
        exchange(&server.path, b"{\"command\":\"kill\"}\n")["ok"],
        false
    );
    assert_eq!(
        exchange(&server.path, &vec![b'x'; REQUEST_CAP + 1])["ok"],
        false
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn unsafe_directory_and_existing_socket_paths_are_preserved() {
    let fixture = Fixture::new();
    private_directory(&fixture.root).unwrap();
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Server::bind(fixture.state.clone(), fixture.dispatcher(), &fixture.root).is_err());
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = fixture.root.join(format!("{}.sock", std::process::id()));
    fs::write(&marker, b"keep").unwrap();
    assert!(Server::bind(fixture.state.clone(), fixture.dispatcher(), &fixture.root).is_err());
    assert_eq!(fs::read(marker).unwrap(), b"keep");
}

#[test]
fn symlinked_socket_directory_is_refused() {
    let fixture = Fixture::new();
    let real = fixture.root.with_extension("real");
    private_directory(&real).unwrap();
    std::os::unix::fs::symlink(&real, &fixture.root).unwrap();
    assert!(Server::bind(fixture.state.clone(), fixture.dispatcher(), &fixture.root).is_err());
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    fs::remove_dir(real).unwrap();
}

#[test]
fn cleanup_never_deletes_a_replaced_socket_path() {
    let fixture = Fixture::new();
    let server = Server::bind(fixture.state.clone(), fixture.dispatcher(), &fixture.root).unwrap();
    let path = server.path.clone();
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"replacement").unwrap();
    drop(server);
    assert_eq!(fs::read(path).unwrap(), b"replacement");
}

#[test]
fn replies_expire_and_pending_work_is_bounded() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .state
            .request(Request::Inspect, &fixture.dispatcher(), UI_TIMEOUT)["ok"],
        false
    );
    fixture.ready();
    let dispatch: Dispatcher = Arc::new(|_| Ok(()));
    let response = fixture
        .state
        .request(Request::Inspect, &dispatch, Duration::from_millis(10));
    assert_eq!(response["error"], "Discovery UI reply timed out");
    assert!(fixture.state.pending.lock().unwrap().is_empty());
    assert!(fixture.state.reply(1, json!({"ok":true})).is_err());
    let (sender, _) = mpsc::channel();
    fixture.state.pending.lock().unwrap().insert(9, sender);
    assert_eq!(
        fixture
            .state
            .request(Request::Inspect, &dispatch, UI_TIMEOUT)["error"],
        "Another automation request is pending"
    );
    fixture.state.stop();
    assert!(fixture.state.pending.lock().unwrap().is_empty());
}

#[test]
fn peer_uid_and_reply_validation_fail_closed() {
    let (one, _two) = UnixStream::pair().unwrap();
    assert!(same_user(peer_uid(&one)));
    assert!(!same_user(Ok(unsafe { libc::geteuid() } + 1)));
    assert!(!same_user(Err(std::io::Error::from(
        std::io::ErrorKind::PermissionDenied
    ))));
    let state = BridgeState::new(true);
    assert!(state.reply(1, json!({"not":"a reply"})).is_err());
    assert!(state
        .reply(1, json!({"ok":true,"result":"x".repeat(RESPONSE_CAP)}))
        .is_err());
}
