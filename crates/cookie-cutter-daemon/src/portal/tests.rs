//! Private socket-pair portal peer. No session bus or process-wide environment is used.
use super::*;
use std::sync::{Arc, Mutex};
use zbus::{MessageStream, connection::Builder};

const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";

#[derive(Clone, Copy)]
enum Reply {
    Success,
    Declined,
    Failed,
    RemoteUri,
    InvalidUri,
    WrongUriType,
    MissingUri,
    Malformed,
    WrongHandle,
    PendingResponse,
    PendingMethod,
}

#[derive(Default)]
struct State {
    path: Mutex<Option<String>>,
    closed: Mutex<Vec<String>>,
    stall_close: AtomicBool,
}

struct Fixture {
    server: Connection,
    client: Connection,
    state: Arc<State>,
    reply: Reply,
    version: u32,
    targets: u32,
}
impl Fixture {
    async fn new(reply: Reply, version: u32, targets: u32) -> Self {
        let (server_socket, client_socket) = std::os::unix::net::UnixStream::pair().unwrap();
        let (server, client) = future::zip(
            Builder::unix_stream(server_socket)
                .server(zbus::Guid::generate())
                .unwrap()
                .p2p()
                .unique_name(":1.1")
                .unwrap()
                .build(),
            Builder::unix_stream(client_socket).p2p().build(),
        )
        .await;
        let client = client.unwrap();
        client.set_unique_name(":1.2").unwrap();
        Self {
            server: server.unwrap(),
            client,
            state: Arc::default(),
            reply,
            version,
            targets,
        }
    }

    async fn request(
        &self,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<PathBuf, PortalError> {
        // Poll the private wire peer alongside the unchanged production request.
        // The peer remains able to receive Close while Screenshot is unanswered.
        let mut messages = MessageStream::from(&self.server);
        future::race(request(&self.client, cancel, deadline), async {
            self.serve(&mut messages).await;
            unreachable!("the private portal peer unexpectedly disconnected");
        })
        .await
    }

    async fn serve(&self, messages: &mut MessageStream) {
        while let Some(message) = messages.next().await {
            let message = message.unwrap();
            let header = message.header();
            if header.message_type() != zbus::message::Type::MethodCall {
                continue;
            }
            let member = header.member().unwrap().as_str();
            let body = message.body();
            match member {
                "GetNameOwner" => {
                    let name: &str = body.deserialize().unwrap();
                    assert_eq!(name, DESTINATION);
                    self.server.reply(&header, &":1.1").await.unwrap();
                }
                "Get" => {
                    let (interface, property): (&str, &str) = body.deserialize().unwrap();
                    assert_eq!(interface, "org.freedesktop.portal.Screenshot");
                    let value = match property {
                        "version" => self.version,
                        "AvailableTargets" => self.targets,
                        _ => panic!("unexpected property {property}"),
                    };
                    self.server
                        .reply(&header, &Value::from(value))
                        .await
                        .unwrap();
                }
                "GetAll" => {
                    let values = HashMap::from([
                        ("version", Value::from(self.version)),
                        ("AvailableTargets", Value::from(self.targets)),
                    ]);
                    self.server.reply(&header, &values).await.unwrap();
                }
                "Screenshot" => {
                    let (parent, options): (&str, HashMap<&str, OwnedValue>) =
                        body.deserialize().unwrap();
                    assert!(parent.is_empty());
                    assert!(!bool::try_from(options.get("interactive").unwrap()).unwrap());
                    assert!(!bool::try_from(options.get("modal").unwrap()).unwrap());
                    if self.version >= 3 {
                        assert_eq!(u32::try_from(options.get("target").unwrap()).unwrap(), 1);
                    } else {
                        assert!(!options.contains_key("target"));
                    }
                    let token = <&str>::try_from(options.get("handle_token").unwrap()).unwrap();
                    let sender = header
                        .sender()
                        .unwrap()
                        .as_str()
                        .trim_start_matches(':')
                        .replace('.', "_");
                    let path = format!("{OBJECT}/request/{sender}/{token}");
                    *self.state.path.lock().unwrap() = Some(path.clone());
                    let destination = header.sender().unwrap().as_str();
                    let handle = match self.reply {
                        Reply::PendingMethod => continue,
                        Reply::PendingResponse => path.clone(),
                        Reply::WrongHandle => format!("{path}_different"),
                        Reply::Malformed => {
                            self.server
                                .emit_signal(
                                    Some(destination),
                                    path.as_str(),
                                    REQUEST_INTERFACE,
                                    "Response",
                                    &("wrong signature",),
                                )
                                .await
                                .unwrap();
                            path.clone()
                        }
                        reply => {
                            let (code, values) = match reply {
                                Reply::Success => (
                                    0_u32,
                                    HashMap::from([(
                                        "uri",
                                        Value::from("file:///tmp/portal%20image.png"),
                                    )]),
                                ),
                                Reply::Declined => (1, HashMap::new()),
                                Reply::Failed => (2, HashMap::new()),
                                Reply::RemoteUri => (
                                    0,
                                    HashMap::from([(
                                        "uri",
                                        Value::from("https://example.test/image.png"),
                                    )]),
                                ),
                                Reply::InvalidUri => {
                                    (0, HashMap::from([("uri", Value::from("file:///tmp/%GG"))]))
                                }
                                Reply::WrongUriType => {
                                    (0, HashMap::from([("uri", Value::from(42_u32))]))
                                }
                                Reply::MissingUri => (0, HashMap::new()),
                                _ => unreachable!(),
                            };
                            // Signal deliberately precedes the method reply.
                            self.server
                                .emit_signal(
                                    Some(destination),
                                    path.as_str(),
                                    REQUEST_INTERFACE,
                                    "Response",
                                    &(code, values),
                                )
                                .await
                                .unwrap();
                            async_io::Timer::after(Duration::from_millis(15)).await;
                            path.clone()
                        }
                    };
                    self.server
                        .reply(&header, &OwnedObjectPath::try_from(handle).unwrap())
                        .await
                        .unwrap();
                }
                "Close" => {
                    let path = header.path().unwrap().as_str().to_owned();
                    self.state.closed.lock().unwrap().push(path);
                    if !self.state.stall_close.load(Ordering::Acquire) {
                        self.server.reply(&header, &()).await.unwrap();
                    }
                }
                _ => panic!("unexpected method {member}"),
            }
        }
    }

    async fn wait_started(&self) {
        while self.state.path.lock().unwrap().is_none() {
            async_io::Timer::after(Duration::from_millis(2)).await;
        }
    }

    fn closed(&self) -> Vec<String> {
        self.state.closed.lock().unwrap().clone()
    }
    fn path(&self) -> String {
        self.state.path.lock().unwrap().clone().unwrap()
    }
}

fn run_test(operation: impl Future<Output = ()>) {
    async_io::block_on(future::race(operation, async {
        async_io::Timer::after(Duration::from_secs(5)).await;
        panic!("private portal fixture exceeded its deadline");
    }));
}

#[test]
fn fast_response_before_method_reply_is_received_on_versions_two_and_three() {
    run_test(async {
        for version in [2, 3] {
            let fixture = Fixture::new(Reply::Success, version, 1).await;
            let result = fixture
                .request(
                    &AtomicBool::new(false),
                    Instant::now() + Duration::from_secs(2),
                )
                .await;
            assert_eq!(result, Ok(PathBuf::from("/tmp/portal image.png")));
            assert!(fixture.closed().is_empty());
        }
    });
}

#[test]
fn decline_failure_and_malformed_responses_close_the_request() {
    run_test(async {
        for (reply, expected) in [
            (Reply::Declined, PortalError::Declined),
            (Reply::Failed, PortalError::Failed),
            (Reply::RemoteUri, PortalError::InvalidResponse),
            (Reply::InvalidUri, PortalError::InvalidResponse),
            (Reply::WrongUriType, PortalError::InvalidResponse),
            (Reply::MissingUri, PortalError::InvalidResponse),
            (Reply::Malformed, PortalError::InvalidResponse),
        ] {
            let fixture = Fixture::new(reply, 2, 1).await;
            let result = fixture
                .request(
                    &AtomicBool::new(false),
                    Instant::now() + Duration::from_secs(2),
                )
                .await;
            assert_eq!(result, Err(expected));
            assert_eq!(fixture.closed(), vec![fixture.path()]);
        }
    });
}

#[test]
fn cancellation_closes_request_while_response_or_method_reply_is_pending() {
    run_test(async {
        for reply in [Reply::PendingResponse, Reply::PendingMethod] {
            let fixture = Fixture::new(reply, 2, 1).await;
            let cancel = AtomicBool::new(false);
            let (result, ()) = future::zip(
                fixture.request(&cancel, Instant::now() + Duration::from_secs(2)),
                async {
                    fixture.wait_started().await;
                    cancel.store(true, Ordering::Release);
                },
            )
            .await;
            assert_eq!(result, Err(PortalError::Cancelled));
            assert_eq!(fixture.closed(), vec![fixture.path()]);
        }
    });
}

#[test]
fn deadline_closes_request_while_response_or_method_reply_is_pending() {
    run_test(async {
        for reply in [Reply::PendingResponse, Reply::PendingMethod] {
            let fixture = Fixture::new(reply, 2, 1).await;
            let started = Instant::now();
            let result = fixture
                .request(
                    &AtomicBool::new(false),
                    started + Duration::from_millis(400),
                )
                .await;
            assert_eq!(result, Err(PortalError::Timeout));
            assert_eq!(fixture.closed(), vec![fixture.path()]);
            assert!(started.elapsed() < Duration::from_secs(2));
        }
    });
}

#[test]
fn mismatched_returned_handle_closes_both_handles_and_rejects_the_response() {
    run_test(async {
        let fixture = Fixture::new(Reply::WrongHandle, 2, 1).await;
        let result = fixture
            .request(
                &AtomicBool::new(false),
                Instant::now() + Duration::from_secs(2),
            )
            .await;
        assert_eq!(result, Err(PortalError::InvalidResponse));
        let path = fixture.path();
        assert_eq!(fixture.closed(), vec![format!("{path}_different"), path]);
    });
}

#[test]
fn version_three_without_whole_desktop_target_is_unavailable() {
    run_test(async {
        let fixture = Fixture::new(Reply::Success, 3, 2).await;
        let result = fixture
            .request(
                &AtomicBool::new(false),
                Instant::now() + Duration::from_secs(2),
            )
            .await;
        assert_eq!(result, Err(PortalError::Unavailable));
        assert!(fixture.state.path.lock().unwrap().is_none());
    });
}

#[test]
fn an_unresponsive_close_does_not_hold_the_capture_worker_indefinitely() {
    run_test(async {
        let fixture = Fixture::new(Reply::PendingResponse, 2, 1).await;
        fixture.state.stall_close.store(true, Ordering::Release);
        let started = Instant::now();
        let result = fixture
            .request(
                &AtomicBool::new(false),
                started + Duration::from_millis(400),
            )
            .await;
        assert_eq!(result, Err(PortalError::Timeout));
        assert_eq!(fixture.closed(), vec![fixture.path()]);
        assert!(started.elapsed() < Duration::from_secs(2));
    });
}
