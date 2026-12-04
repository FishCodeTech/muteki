use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use muteki_channel::codec::{read_preface, write_preface};
use muteki_channel::headers::{STATIC_HEADER_NAMES, STATIC_HEADER_VALUES};
use muteki_channel::wire::{
    decode_frame, decode_preface, encode_frame_with_stats, encode_preface, EncodeOptions, Frame,
    FrameBody, GoAwayPayload, HelloPayload, OpKind, OpenReqPayload, OpenResPayload, ResetPayload,
    CAP_HDR_DICT, CAP_ZSTD, FLAG_BINARY, FLAG_COMPRESSED_ZSTD, FLAG_FIN,
};
use muteki_channel::{
    connect_endpoint, load_or_generate_cert, BoxFuture, ChannelDuplex, ChannelEndpoint,
    ChannelError, ChannelHandler, ChannelRequest, ChannelResponse, Client, ClientConfig,
    ConnectOptions, DuplexMessage, InProcessPipe, PeerContext, QuicListener, Server, ServerConfig,
    TcpChannelListener, TlsChannelListener, WsByteStream,
};
#[cfg(unix)]
use muteki_channel::UnixChannelListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify};

struct TestHandler {
    sse_cancelled: Arc<AtomicBool>,
    sse_cancel_notify: Arc<Notify>,
    seen_requests: Arc<AtomicUsize>,
}

impl TestHandler {
    fn new() -> Self {
        Self {
            sse_cancelled: Arc::new(AtomicBool::new(false)),
            sse_cancel_notify: Arc::new(Notify::new()),
            seen_requests: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl ChannelHandler for TestHandler {
    fn handle_request(
        &self,
        ctx: PeerContext,
        req: ChannelRequest,
    ) -> BoxFuture<'_, Result<ChannelResponse, ChannelError>> {
        let sse_cancelled = self.sse_cancelled.clone();
        let sse_cancel_notify = self.sse_cancel_notify.clone();
        let seen_requests = self.seen_requests.clone();
        Box::pin(async move {
            seen_requests.fetch_add(1, Ordering::Relaxed);
            let path = req.path_and_query.as_str();
            if path == "/api/auth/whoami" {
                let token = ctx.auth_token.read().await.clone();
                return ChannelResponse::json(
                    StatusCode::OK,
                    &serde_json::json!({
                        "transport": ctx.transport,
                        "in_process": ctx.is_in_process,
                        "desktop_control": ctx.desktop_control_authorized,
                        "token": token,
                    }),
                );
            }
            if path.starts_with("/api/threads/") && req.method == Method::POST {
                let body = req.body.collect_bytes().await?;
                let mut headers = HeaderMap::new();
                headers.insert(
                    http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                return Ok(ChannelResponse::bytes(StatusCode::CREATED, headers, body));
            }
            if path == "/api/runs/large" {
                let total = req.body.collect_bytes().await?;
                let mut out = Vec::with_capacity(2_500_000);
                out.extend_from_slice(&total);
                while out.len() < 2_400_000 {
                    out.extend_from_slice(b"chunk-payload-0123456789abcdef");
                }
                let mut headers = HeaderMap::new();
                headers.insert(
                    http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                return Ok(ChannelResponse::bytes(StatusCode::OK, headers, out));
            }
            if path == "/api/runs/sse" {
                let (tx, rx) = mpsc::channel::<Result<Bytes, ChannelError>>(8);
                tokio::spawn(async move {
                    let mut seq = 0u64;
                    loop {
                        let chunk = format!("data: {{\"seq\":{seq}}}\n\n");
                        if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                            sse_cancelled.store(true, Ordering::Release);
                            sse_cancel_notify.notify_waiters();
                            break;
                        }
                        seq += 1;
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                });
                let mut headers = HeaderMap::new();
                headers.insert(
                    http::header::CONTENT_TYPE,
                    HeaderValue::from_static("text/event-stream"),
                );
                return Ok(ChannelResponse::stream(StatusCode::OK, headers, rx));
            }
            if path.starts_with("/api/settings/") {
                let idx = req
                    .headers
                    .get("x-request-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                return ChannelResponse::json(
                    StatusCode::OK,
                    &serde_json::json!({ "path": path, "req_id": idx }),
                );
            }
            ChannelResponse::json(StatusCode::NOT_FOUND, &serde_json::json!({ "error": "not_found" }))
        })
    }

    fn handle_duplex(
        &self,
        _ctx: PeerContext,
        path: String,
        _headers: HeaderMap,
        mut duplex: ChannelDuplex,
    ) -> BoxFuture<'_, Result<(), ChannelError>> {
        Box::pin(async move {
            while let Some(item) = duplex.recv().await {
                match item? {
                    DuplexMessage::Text(text) => {
                        duplex
                            .send(DuplexMessage::Text(format!("{path}:{text}")))
                            .await?;
                    }
                    DuplexMessage::Binary(bin) => {
                        duplex.send(DuplexMessage::Binary(bin)).await?;
                    }
                    DuplexMessage::Close(reason) => {
                        let _ = duplex.send(DuplexMessage::Close(reason)).await;
                        break;
                    }
                }
            }
            Ok(())
        })
    }
}

#[test]
fn wire_and_header_dict_roundtrip() {
    let preface = encode_preface(CAP_ZSTD | CAP_HDR_DICT);
    assert_eq!(decode_preface(&preface).unwrap(), CAP_ZSTD | CAP_HDR_DICT);

    let mut headers = HeaderMap::new();
    for (i, &name) in STATIC_HEADER_NAMES.iter().enumerate() {
        let val = STATIC_HEADER_VALUES[i % STATIC_HEADER_VALUES.len()];
        headers.insert(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(val).unwrap(),
        );
    }
    headers.insert("x-custom-test", HeaderValue::from_static("custom-value-123"));

    let frames = vec![
        Frame {
            stream_id: 0,
            flags: 0,
            body: FrameBody::Hello(HelloPayload {
                negotiated_flags: CAP_ZSTD | CAP_HDR_DICT,
                max_frame_size: 16 * 1024 * 1024,
                initial_stream_window: 2 * 1024 * 1024,
                initial_conn_window: 8 * 1024 * 1024,
                auth_token: Some("tok-abc".into()),
                desktop_control_token: Some("ctrl-xyz".into()),
                peer_label: "test-peer".into(),
            }),
        },
        Frame {
            stream_id: 0,
            flags: 0,
            body: FrameBody::Ping([1, 2, 3, 4, 5, 6, 7, 8]),
        },
        Frame {
            stream_id: 0,
            flags: 0,
            body: FrameBody::Pong([8, 7, 6, 5, 4, 3, 2, 1]),
        },
        Frame {
            stream_id: 0,
            flags: 0,
            body: FrameBody::GoAway(GoAwayPayload {
                last_stream_id: 99,
                code: 0,
                reason: "shutdown".into(),
            }),
        },
        Frame {
            stream_id: 3,
            flags: 0,
            body: FrameBody::WindowUpdate(65536),
        },
        Frame {
            stream_id: 1,
            flags: FLAG_FIN,
            body: FrameBody::OpenReq(OpenReqPayload {
                op_kind: OpKind::Rpc,
                method: Method::POST,
                path_and_query: "/api/threads/t1/messages?limit=20".into(),
                headers: headers.clone(),
                body: Bytes::from_static(b"{\"hello\":\"world\"}"),
            }),
        },
        Frame {
            stream_id: 1,
            flags: FLAG_FIN,
            body: FrameBody::OpenRes(OpenResPayload {
                status: StatusCode::OK,
                headers,
                body: Bytes::from_static(b"{\"ok\":true}"),
            }),
        },
        Frame {
            stream_id: 5,
            flags: FLAG_BINARY,
            body: FrameBody::Data(Bytes::from_static(&[0xde, 0xad, 0xbe, 0xef])),
        },
        Frame {
            stream_id: 5,
            flags: 0,
            body: FrameBody::Reset(ResetPayload {
                code: 4,
                message: "cancelled".into(),
            }),
        },
        Frame {
            stream_id: 0,
            flags: 0,
            body: FrameBody::AuthUpdate(Some("new-token".into())),
        },
        Frame {
            stream_id: 0,
            flags: 0,
            body: FrameBody::AuthUpdate(None),
        },
    ];

    for frame in frames {
        let opts_dict = EncodeOptions {
            use_zstd: false,
            use_hdr_dict: true,
            compressible: false,
            max_frame_size: 16 * 1024 * 1024,
        };
        let (wire_dict, _, _) = encode_frame_with_stats(&frame, opts_dict).unwrap();
        let header: [u8; 9] = wire_dict[..9].try_into().unwrap();
        let (decoded, _) = decode_frame(header, &wire_dict[9..], 16 * 1024 * 1024).unwrap();
        assert_eq!(decoded, frame);

        let opts_raw = EncodeOptions {
            use_zstd: false,
            use_hdr_dict: false,
            compressible: false,
            max_frame_size: 16 * 1024 * 1024,
        };
        let (wire_raw, _, _) = encode_frame_with_stats(&frame, opts_raw).unwrap();
        if matches!(frame.body, FrameBody::OpenReq(_) | FrameBody::OpenRes(_)) {
            assert!(wire_dict.len() < wire_raw.len());
        }
    }
}

#[test]
fn zstd_compression_ratio_and_skip_incompressible() {
    let mut big_json = String::from("{\"items\":[");
    for i in 0..200 {
        if i > 0 {
            big_json.push(',');
        }
        big_json.push_str(&format!("{{\"id\":{i},\"name\":\"muteki-channel-item-{i}\"}}"));
    }
    big_json.push_str("]}");

    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    let frame = Frame {
        stream_id: 1,
        flags: FLAG_FIN,
        body: FrameBody::OpenRes(OpenResPayload {
            status: StatusCode::OK,
            headers,
            body: Bytes::from(big_json),
        }),
    };

    let (wire, raw_len, wire_len) = encode_frame_with_stats(
        &frame,
        EncodeOptions {
            use_zstd: true,
            use_hdr_dict: true,
            compressible: true,
            max_frame_size: 16 * 1024 * 1024,
        },
    )
    .unwrap();
    assert!(raw_len >= 512);
    assert!(wire_len * 3 < raw_len);
    assert_ne!(wire[1] & FLAG_COMPRESSED_ZSTD, 0);

    let header: [u8; 9] = wire[..9].try_into().unwrap();
    let (decoded, _) = decode_frame(header, &wire[9..], 16 * 1024 * 1024).unwrap();
    assert_eq!(decoded, frame);

    let small_frame = Frame {
        stream_id: 3,
        flags: FLAG_FIN,
        body: FrameBody::Data(Bytes::from_static(b"{\"ok\":true}")),
    };
    let (small_wire, _, _) = encode_frame_with_stats(
        &small_frame,
        EncodeOptions {
            use_zstd: true,
            use_hdr_dict: true,
            compressible: true,
            max_frame_size: 16 * 1024 * 1024,
        },
    )
    .unwrap();
    assert_eq!(small_wire[1] & FLAG_COMPRESSED_ZSTD, 0);

    let binary_frame = Frame {
        stream_id: 5,
        flags: FLAG_BINARY,
        body: FrameBody::Data(Bytes::from(vec![0xaa; 2048])),
    };
    let (bin_wire, _, _) = encode_frame_with_stats(
        &binary_frame,
        EncodeOptions {
            use_zstd: true,
            use_hdr_dict: true,
            compressible: false,
            max_frame_size: 16 * 1024 * 1024,
        },
    )
    .unwrap();
    assert_eq!(bin_wire[1] & FLAG_COMPRESSED_ZSTD, 0);
}

#[test]
fn endpoint_uri_parsing_and_formatting() {
    let pin = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let cases = [
        "muteki+pipe://local",
        "muteki+unix:///tmp/muteki-test.sock",
        "muteki+tcp://127.0.0.1:9443",
        &format!("muteki+tls://127.0.0.1:9443?pin=sha256:{pin}"),
        &format!("muteki+quic://127.0.0.1:9443?pin=sha256:{pin}"),
        "muteki+ws://127.0.0.1:3000/api/channel",
        &format!("muteki+wss://example.com:9443/api/channel?pin=sha256:{pin}"),
        "http://127.0.0.1:3000",
        "https://example.com:8443",
    ];
    for raw in cases {
        let ep = ChannelEndpoint::parse(raw).unwrap();
        let formatted = ep.to_string();
        let reparsed = ChannelEndpoint::parse(&formatted).unwrap();
        assert_eq!(ep, reparsed);
    }
    assert!(ChannelEndpoint::parse("muteki+tls://127.0.0.1:9443?pin=sha256:bad").is_err());
    assert!(ChannelEndpoint::parse("ftp://127.0.0.1:21").is_err());
}

#[tokio::test]
async fn in_process_pipe_concurrent_mux_auth_duplex_and_early_drop() {
    let (client_pipe, server_pipe) = InProcessPipe::pair(64 * 1024);
    let handler = Arc::new(TestHandler::new());
    let handler_srv = handler.clone();

    let server_task = tokio::spawn(async move {
        Server::serve(
            server_pipe,
            handler_srv,
            ServerConfig {
                transport: "pipe",
                is_in_process: true,
                enable_zstd: false,
                desktop_control_token: Some("secret-ctrl".into()),
                ..ServerConfig::default()
            },
        )
        .await
    });

    let client = Client::connect(
        client_pipe,
        ClientConfig {
            transport_name: "pipe".into(),
            enable_zstd: false,
            auth_token: Some("tok-initial".into()),
            desktop_control_token: Some("secret-ctrl".into()),
            ..ClientConfig::default()
        },
    )
    .await
    .unwrap();

    let rtt = client.ping().await.unwrap();
    assert!(rtt < Duration::from_secs(2));

    let res = client
        .request(ChannelRequest::new(Method::GET, "/api/auth/whoami"))
        .await
        .unwrap();
    let (status, _, body) = res.collect_bytes().await.unwrap();
    assert_eq!(status, StatusCode::OK);
    let whoami: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(whoami["transport"], "pipe");
    assert_eq!(whoami["in_process"], true);
    assert_eq!(whoami["desktop_control"], true);
    assert_eq!(whoami["token"], "tok-initial");

    client.update_auth(Some("tok-updated".into())).await.unwrap();
    let res2 = client
        .request(ChannelRequest::new(Method::GET, "/api/auth/whoami"))
        .await
        .unwrap();
    let (_, _, body2) = res2.collect_bytes().await.unwrap();
    let whoami2: serde_json::Value = serde_json::from_slice(&body2).unwrap();
    assert_eq!(whoami2["token"], "tok-updated");

    client.update_auth(None).await.unwrap();
    let res3 = client
        .request(ChannelRequest::new(Method::GET, "/api/auth/whoami"))
        .await
        .unwrap();
    let (_, _, body3) = res3.collect_bytes().await.unwrap();
    let whoami3: serde_json::Value = serde_json::from_slice(&body3).unwrap();
    assert!(whoami3["token"].is_null());

    let mut handles = Vec::new();
    for i in 0..20usize {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            let mut req = ChannelRequest::new(Method::GET, format!("/api/settings/item-{i}"));
            req.headers.insert(
                HeaderName::from_static("x-request-id"),
                HeaderValue::from_str(&format!("req-{i}")).unwrap(),
            );
            let res = c.request(req).await.unwrap();
            let (st, _, b) = res.collect_bytes().await.unwrap();
            assert_eq!(st, StatusCode::OK);
            let val: serde_json::Value = serde_json::from_slice(&b).unwrap();
            assert_eq!(val["req_id"], format!("req-{i}"));
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    let large_req_body = vec![b'x'; 128 * 1024];
    let large_res = client
        .request(ChannelRequest::rpc(
            Method::POST,
            "/api/runs/large",
            HeaderMap::new(),
            large_req_body.clone(),
        ))
        .await
        .unwrap();
    let (st, _, large_out) = large_res.collect_bytes().await.unwrap();
    assert_eq!(st, StatusCode::OK);
    assert!(large_out.len() >= 2_400_000);
    assert_eq!(&large_out[..large_req_body.len()], &large_req_body[..]);

    let mut duplex = client
        .open_duplex("/api/terminal/ws", HeaderMap::new())
        .await
        .unwrap();
    duplex.send(DuplexMessage::Text("ls -la".into())).await.unwrap();
    match duplex.recv().await.unwrap().unwrap() {
        DuplexMessage::Text(t) => assert_eq!(t, "/api/terminal/ws:ls -la"),
        other => panic!("unexpected duplex message: {other:?}"),
    }
    duplex
        .send(DuplexMessage::Binary(Bytes::from_static(&[1, 2, 3, 4])))
        .await
        .unwrap();
    match duplex.recv().await.unwrap().unwrap() {
        DuplexMessage::Binary(b) => assert_eq!(b.as_ref(), &[1, 2, 3, 4]),
        other => panic!("unexpected duplex message: {other:?}"),
    }
    duplex.close().await.unwrap();
    let _ = duplex.recv().await;
    drop(duplex);

    let mut sse_res = client
        .request(ChannelRequest::event_stream("/api/runs/sse", HeaderMap::new()))
        .await
        .unwrap();
    assert_eq!(sse_res.status, StatusCode::OK);
    let first_chunk = sse_res.body.next().await.unwrap().unwrap();
    assert!(first_chunk.starts_with(b"data: "));
    drop(sse_res);

    let deadline = Instant::now() + Duration::from_secs(3);
    while !handler.sse_cancelled.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "server SSE task did not cancel on client drop");
        let _ = tokio::time::timeout(
            Duration::from_millis(100),
            handler.sse_cancel_notify.notified(),
        )
        .await;
    }

    let stats = client.stats();
    assert_eq!(stats.transport, "pipe");
    assert!(stats.tx_raw_bytes > 0);
    assert!(stats.rx_raw_bytes > 0);

    client.close().await;
    assert!(client.is_closed());
    let _ = server_task.await;
}

#[tokio::test]
async fn tcp_tls_pin_and_quic_pin_transports() {
    let temp = std::env::temp_dir().join(format!(
        "muteki-channel-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp);

    let mat1 = load_or_generate_cert(&temp, &["127.0.0.1".into()]).unwrap();
    let mat2 = load_or_generate_cert(&temp, &["127.0.0.1".into()]).unwrap();
    assert_eq!(mat1.fingerprint_sha256, mat2.fingerprint_sha256);

    let handler = Arc::new(TestHandler::new());

    let tcp_listener = TcpChannelListener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let tcp_addr = tcp_listener.local_addr();
    let tcp_handler = handler.clone();
    let tcp_srv = tokio::spawn(async move {
        let (stream, peer) = tcp_listener.accept().await.unwrap();
        let _ = Server::serve(
            stream,
            tcp_handler,
            ServerConfig {
                transport: "tcp",
                peer_addr: Some(peer),
                ..ServerConfig::default()
            },
        )
        .await;
    });
    let tcp_ep = ChannelEndpoint::parse(&format!("muteki+tcp://{tcp_addr}")).unwrap();
    let tcp_client = connect_endpoint(&tcp_ep, ConnectOptions::default())
        .await
        .unwrap();
    let tcp_res = tcp_client
        .request(ChannelRequest::rpc(
            Method::POST,
            "/api/threads/123",
            HeaderMap::new(),
            "hello-tcp",
        ))
        .await
        .unwrap();
    let (st, _, b) = tcp_res.collect_bytes().await.unwrap();
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(b.as_ref(), b"hello-tcp");
    tcp_client.close().await;
    let _ = tcp_srv.await;

    let tls_listener = TlsChannelListener::bind("127.0.0.1:0".parse().unwrap(), &mat1)
        .await
        .unwrap();
    let tls_addr = tls_listener.local_addr();
    let tls_pin = tls_listener.fingerprint_hex().to_owned();
    let tls_handler = handler.clone();
    let tls_srv = tokio::spawn(async move {
        for _ in 0..2 {
            if let Ok((stream, peer)) = tls_listener.accept().await {
                let h = tls_handler.clone();
                tokio::spawn(async move {
                    let _ = Server::serve(
                        stream,
                        h,
                        ServerConfig {
                            transport: "tls",
                            peer_addr: Some(peer),
                            ..ServerConfig::default()
                        },
                    )
                    .await;
                });
            }
        }
    });

    let tls_good_ep =
        ChannelEndpoint::parse(&format!("muteki+tls://{tls_addr}?pin=sha256:{tls_pin}")).unwrap();
    let tls_client = connect_endpoint(&tls_good_ep, ConnectOptions::default())
        .await
        .unwrap();
    let tls_res = tls_client
        .request(ChannelRequest::new(Method::GET, "/api/auth/whoami"))
        .await
        .unwrap();
    let (st, _, body) = tls_res.collect_bytes().await.unwrap();
    assert_eq!(st, StatusCode::OK);
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(val["transport"], "tls");
    assert_eq!(val["desktop_control"], false);
    tls_client.close().await;

    let bad_pin = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    let tls_bad_ep =
        ChannelEndpoint::parse(&format!("muteki+tls://{tls_addr}?pin=sha256:{bad_pin}")).unwrap();
    assert!(connect_endpoint(&tls_bad_ep, ConnectOptions::default())
        .await
        .is_err());
    drop(tls_srv);

    let quic_listener = QuicListener::bind("127.0.0.1:0".parse().unwrap(), &mat1).unwrap();
    let quic_addr = quic_listener.local_addr();
    let quic_pin = quic_listener.fingerprint_hex().to_owned();
    let quic_handler = handler.clone();
    let quic_srv = tokio::spawn(async move {
        for _ in 0..2 {
            if let Ok((stream, peer)) = quic_listener.accept().await {
                let h = quic_handler.clone();
                tokio::spawn(async move {
                    let _ = Server::serve(
                        stream,
                        h,
                        ServerConfig {
                            transport: "quic",
                            peer_addr: Some(peer),
                            ..ServerConfig::default()
                        },
                    )
                    .await;
                });
            }
        }
    });

    let quic_good_ep =
        ChannelEndpoint::parse(&format!("muteki+quic://{quic_addr}?pin=sha256:{quic_pin}"))
            .unwrap();
    let quic_client = connect_endpoint(&quic_good_ep, ConnectOptions::default())
        .await
        .unwrap();
    let quic_res = quic_client
        .request(ChannelRequest::rpc(
            Method::POST,
            "/api/threads/quic-1",
            HeaderMap::new(),
            "hello-quic",
        ))
        .await
        .unwrap();
    let (st, _, qb) = quic_res.collect_bytes().await.unwrap();
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(qb.as_ref(), b"hello-quic");
    quic_client.close().await;

    let quic_bad_ep =
        ChannelEndpoint::parse(&format!("muteki+quic://{quic_addr}?pin=sha256:{bad_pin}"))
            .unwrap();
    assert!(connect_endpoint(&quic_bad_ep, ConnectOptions::default())
        .await
        .is_err());
    drop(quic_srv);

    #[cfg(unix)]
    {
        let sock_path = temp.join("channel.sock");
        let unix_listener = UnixChannelListener::bind(&sock_path).unwrap();
        let unix_handler = handler.clone();
        let unix_srv = tokio::spawn(async move {
            let stream = unix_listener.accept().await.unwrap();
            let _ = Server::serve(
                stream,
                unix_handler,
                ServerConfig {
                    transport: "unix",
                    enable_zstd: false,
                    ..ServerConfig::default()
                },
            )
            .await;
        });
        let unix_ep =
            ChannelEndpoint::parse(&format!("muteki+unix://{}", sock_path.display())).unwrap();
        let unix_client = connect_endpoint(&unix_ep, ConnectOptions::default())
            .await
            .unwrap();
        let unix_res = unix_client
            .request(ChannelRequest::new(Method::GET, "/api/auth/whoami"))
            .await
            .unwrap();
        let (st, _, ub) = unix_res.collect_bytes().await.unwrap();
        assert_eq!(st, StatusCode::OK);
        let uval: serde_json::Value = serde_json::from_slice(&ub).unwrap();
        assert_eq!(uval["transport"], "unix");
        unix_client.close().await;
        let _ = unix_srv.await;
    }

    let _ = std::fs::remove_dir_all(&temp);
}

#[tokio::test]
async fn ws_byte_stream_roundtrip() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(TestHandler::new());

    let srv = tokio::spawn(async move {
        let (tcp, peer) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let stream = WsByteStream::new(ws);
        let _ = Server::serve(
            stream,
            handler,
            ServerConfig {
                transport: "ws",
                peer_addr: Some(peer),
                ..ServerConfig::default()
            },
        )
        .await;
    });

    let ep = ChannelEndpoint::parse(&format!("muteki+ws://{addr}/api/channel")).unwrap();
    let client = connect_endpoint(&ep, ConnectOptions::default()).await.unwrap();
    let res = client
        .request(ChannelRequest::rpc(
            Method::POST,
            "/api/threads/ws-1",
            HeaderMap::new(),
            "hello-ws",
        ))
        .await
        .unwrap();
    let (st, _, body) = res.collect_bytes().await.unwrap();
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(body.as_ref(), b"hello-ws");
    client.close().await;
    let _ = srv.await;
}

#[tokio::test]
async fn codec_preface_roundtrip() {
    let (mut a, mut b) = tokio::io::duplex(1024);
    let ((), caps) = tokio::try_join!(
        write_preface(&mut a, CAP_ZSTD | CAP_HDR_DICT),
        read_preface(&mut b)
    )
    .unwrap();
    assert_eq!(caps, CAP_ZSTD | CAP_HDR_DICT);
}

struct MemRegressionHandler {
    slow_open_cancelled: Arc<AtomicBool>,
    slow_open_notify: Arc<Notify>,
}

impl MemRegressionHandler {
    fn new() -> Self {
        Self {
            slow_open_cancelled: Arc::new(AtomicBool::new(false)),
            slow_open_notify: Arc::new(Notify::new()),
        }
    }
}

struct CancelFlagGuard {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Drop for CancelFlagGuard {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

impl ChannelHandler for MemRegressionHandler {
    fn handle_request(
        &self,
        _ctx: PeerContext,
        req: ChannelRequest,
    ) -> BoxFuture<'_, Result<ChannelResponse, ChannelError>> {
        let slow_flag = self.slow_open_cancelled.clone();
        let slow_notify = self.slow_open_notify.clone();
        Box::pin(async move {
            match req.path_and_query.as_str() {
                "/api/flood" => {
                    let (tx, rx) = mpsc::channel::<Result<Bytes, ChannelError>>(8);
                    tokio::spawn(async move {
                        let chunk = Bytes::from(vec![b'A'; 8 * 1024]);
                        for _ in 0..24 {
                            if tx.send(Ok(chunk.clone())).await.is_err() {
                                break;
                            }
                        }
                    });
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        http::header::CONTENT_TYPE,
                        HeaderValue::from_static("application/octet-stream"),
                    );
                    Ok(ChannelResponse::stream(StatusCode::OK, headers, rx))
                }
                "/api/slow-open" => {
                    let _guard = CancelFlagGuard {
                        flag: slow_flag,
                        notify: slow_notify,
                    };
                    let _ = req.body.collect_bytes().await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    ChannelResponse::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
                }
                "/api/echo" => {
                    let body = req.body.collect_bytes().await?;
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        http::header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    );
                    Ok(ChannelResponse::bytes(StatusCode::OK, headers, body))
                }
                _ => ChannelResponse::json(StatusCode::OK, &serde_json::json!({ "ok": true })),
            }
        })
    }

    fn handle_duplex(
        &self,
        _ctx: PeerContext,
        _path: String,
        _headers: HeaderMap,
        mut duplex: ChannelDuplex,
    ) -> BoxFuture<'_, Result<(), ChannelError>> {
        Box::pin(async move {
            while let Some(item) = duplex.recv().await {
                match item? {
                    DuplexMessage::Text(text) => {
                        duplex.send(DuplexMessage::Text(text)).await?;
                    }
                    DuplexMessage::Binary(bin) => {
                        duplex.send(DuplexMessage::Binary(bin)).await?;
                    }
                    DuplexMessage::Close(reason) => {
                        let _ = duplex.send(DuplexMessage::Close(reason)).await;
                        break;
                    }
                }
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn dropped_streams_refund_conn_window_indefinitely() {
    let (client_pipe, server_pipe) = InProcessPipe::pair(32 * 1024);
    let handler = Arc::new(MemRegressionHandler::new());

    let server_task = tokio::spawn(async move {
        Server::serve(
            server_pipe,
            handler,
            ServerConfig {
                transport: "pipe",
                is_in_process: true,
                enable_zstd: false,
                initial_stream_window: 32 * 1024,
                initial_conn_window: 64 * 1024,
                ..ServerConfig::default()
            },
        )
        .await
    });

    let client = Client::connect(
        client_pipe,
        ClientConfig {
            transport_name: "pipe".into(),
            enable_zstd: false,
            initial_stream_window: 32 * 1024,
            initial_conn_window: 64 * 1024,
            ..ClientConfig::default()
        },
    )
    .await
    .unwrap();

    for i in 0..24 {
        let mut resp = tokio::time::timeout(
            Duration::from_secs(5),
            client.request(ChannelRequest::new(Method::GET, "/api/flood")),
        )
        .await
        .expect("flood open timed out")
        .unwrap();
        if i % 2 == 0 {
            let first = tokio::time::timeout(Duration::from_secs(5), resp.body.next())
                .await
                .expect("flood first chunk timed out")
                .unwrap()
                .unwrap();
            assert_eq!(first.len(), 8 * 1024);
        }
        drop(resp);
    }

    let final_resp = tokio::time::timeout(
        Duration::from_secs(5),
        client.request(ChannelRequest::new(Method::GET, "/api/flood")),
    )
    .await
    .expect("final request timed out")
    .unwrap();
    let (_, _, all_bytes) = tokio::time::timeout(
        Duration::from_secs(5),
        final_resp.collect_bytes(),
    )
    .await
    .expect("final collect_bytes timed out (conn window leaked!)")
    .unwrap();
    assert_eq!(all_bytes.len(), 24 * 8 * 1024);

    let limited_resp = client
        .request(ChannelRequest::new(Method::GET, "/api/flood"))
        .await
        .unwrap();
    assert!(limited_resp.collect_bytes_limited(4096).await.is_err());

    let check = client
        .request(ChannelRequest::new(Method::GET, "/api/ok"))
        .await
        .unwrap();
    let (st, _, _) = check.collect_bytes().await.unwrap();
    assert_eq!(st, StatusCode::OK);
    assert_eq!(client.stats().active_streams, 0);

    client.close().await;
    let _ = server_task.await;
}

#[tokio::test]
async fn cancel_request_before_open_res_cleans_up_and_resets_server() {
    let (client_pipe, server_pipe) = InProcessPipe::pair(64 * 1024);
    let handler = Arc::new(MemRegressionHandler::new());
    let handler_srv = handler.clone();

    let server_task = tokio::spawn(async move {
        Server::serve(
            server_pipe,
            handler_srv,
            ServerConfig {
                transport: "pipe",
                is_in_process: true,
                enable_zstd: false,
                ..ServerConfig::default()
            },
        )
        .await
    });

    let client = Client::connect(
        client_pipe,
        ClientConfig {
            transport_name: "pipe".into(),
            enable_zstd: false,
            ..ClientConfig::default()
        },
    )
    .await
    .unwrap();

    let (body_tx, body_rx) = mpsc::channel::<Result<Bytes, ChannelError>>(4);
    let _ = body_tx.send(Ok(Bytes::from_static(b"partial"))).await;
    let req = ChannelRequest::new(Method::POST, "/api/slow-open").with_body_receiver(body_rx);

    let timed_out = tokio::time::timeout(Duration::from_millis(60), client.request(req)).await;
    assert!(timed_out.is_err(), "expected client.request to time out");
    assert_eq!(
        client.stats().active_streams,
        0,
        "pending stream must be cleaned up immediately on cancellation"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    while !handler.slow_open_cancelled.load(Ordering::Acquire) {
        assert!(
            Instant::now() < deadline,
            "server handler was not cancelled after client cancelled before OpenRes"
        );
        let _ = tokio::time::timeout(
            Duration::from_millis(50),
            handler.slow_open_notify.notified(),
        )
        .await;
    }

    drop(body_tx);
    let ok_res = client
        .request(ChannelRequest::new(Method::GET, "/api/ok"))
        .await
        .unwrap();
    assert_eq!(ok_res.status, StatusCode::OK);
    let _ = ok_res.collect_bytes().await.unwrap();
    assert_eq!(client.stats().active_streams, 0);

    client.close().await;
    let _ = server_task.await;
}

#[tokio::test]
async fn client_drop_shuts_down_connection_and_server() {
    let (client_pipe, server_pipe) = InProcessPipe::pair(64 * 1024);
    let handler = Arc::new(MemRegressionHandler::new());

    let server_task = tokio::spawn(async move {
        Server::serve(
            server_pipe,
            handler,
            ServerConfig {
                transport: "pipe",
                is_in_process: true,
                enable_zstd: false,
                ..ServerConfig::default()
            },
        )
        .await
    });

    {
        let client = Client::connect(
            client_pipe,
            ClientConfig {
                transport_name: "pipe".into(),
                enable_zstd: false,
                ..ClientConfig::default()
            },
        )
        .await
        .unwrap();
        let res = client
            .request(ChannelRequest::new(Method::GET, "/api/ok"))
            .await
            .unwrap();
        assert_eq!(res.status, StatusCode::OK);
        let _ = res.collect_bytes().await.unwrap();
    }

    tokio::time::timeout(Duration::from_secs(3), server_task)
        .await
        .expect("server did not shut down after client was dropped")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn high_throughput_bidirectional_no_deadlock() {
    let (client_pipe, server_pipe) = InProcessPipe::pair(16 * 1024);
    let handler = Arc::new(MemRegressionHandler::new());

    let server_task = tokio::spawn(async move {
        Server::serve(
            server_pipe,
            handler,
            ServerConfig {
                transport: "pipe",
                is_in_process: true,
                enable_zstd: true,
                initial_stream_window: 32 * 1024,
                initial_conn_window: 64 * 1024,
                ..ServerConfig::default()
            },
        )
        .await
    });

    let client = Client::connect(
        client_pipe,
        ClientConfig {
            transport_name: "pipe".into(),
            enable_zstd: true,
            initial_stream_window: 32 * 1024,
            initial_conn_window: 64 * 1024,
            ..ClientConfig::default()
        },
    )
    .await
    .unwrap();

    let payload_template = serde_json::json!({
        "entries": (0..4000).map(|i| format!("muteki-bidirectional-load-item-{i}")).collect::<Vec<_>>()
    })
    .to_string();
    let payload_bytes = Bytes::from(payload_template);
    assert!(payload_bytes.len() > 128 * 1024);

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let c = client.clone();
        let body = payload_bytes.clone();
        tasks.push(tokio::spawn(async move {
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            let res = c
                .request(ChannelRequest::rpc(Method::POST, "/api/echo", headers, body.clone()))
                .await
                .unwrap();
            let (st, _, out) = res.collect_bytes().await.unwrap();
            assert_eq!(st, StatusCode::OK);
            assert_eq!(out, body);
        }));
    }

    let c_ping = client.clone();
    tasks.push(tokio::spawn(async move {
        for _ in 0..10 {
            let rtt = c_ping.ping().await.unwrap();
            assert!(rtt < Duration::from_secs(5));
        }
    }));

    let c_duplex = client.clone();
    tasks.push(tokio::spawn(async move {
        let mut duplex = c_duplex
            .open_duplex("/api/duplex", HeaderMap::new())
            .await
            .unwrap();
        for i in 0..64 {
            let msg = format!("msg-{i}-{}", "x".repeat(1024));
            duplex.send(DuplexMessage::Text(msg.clone())).await.unwrap();
            match duplex.recv().await.unwrap().unwrap() {
                DuplexMessage::Text(echo) => assert_eq!(echo, msg),
                other => panic!("unexpected duplex frame: {other:?}"),
            }
        }
        duplex.close().await.unwrap();
        let _ = duplex.recv().await;
    }));

    tokio::time::timeout(Duration::from_secs(15), async {
        for task in tasks {
            task.await.unwrap();
        }
    })
    .await
    .expect("bidirectional high-throughput test deadlocked or timed out");

    assert_eq!(client.stats().active_streams, 0);
    client.close().await;
    let _ = server_task.await;
}
