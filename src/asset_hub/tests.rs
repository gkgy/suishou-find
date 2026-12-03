use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Request {
    line: String,
    content_type: Option<String>,
    body: String,
}

fn read_request(socket: &mut TcpStream) -> Request {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut content_type = None;
    let mut length = 0;
    loop {
        let mut header = String::new();
        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
        let Some((name, value)) = header.trim_end().split_once(':') else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap(),
            "content-type" => content_type = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Request {
        line: line.trim_end().to_owned(),
        content_type,
        body: String::from_utf8(body).unwrap(),
    }
}

fn serve(
    handle: impl FnOnce(Request, TcpStream) + Send + 'static,
) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client {
        endpoint: format!("http://{}", listener.local_addr().unwrap()),
        ..Client::default()
    };
    let task = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "mock did not receive a request");
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("mock accept failed: {error}"),
            }
        };
        let req = read_request(&mut socket);
        handle(req, socket);
    });
    (client, task)
}

fn serve_many(
    expected: usize,
    handle: impl Fn(usize, Request, TcpStream) + Send + 'static,
) -> (Client, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = Client {
        endpoint: format!("http://{}", listener.local_addr().unwrap()),
        ..Client::default()
    };
    let task = thread::spawn(move || {
        for idx in 0..expected {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "mock did not receive request #{idx}"
                        );
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("mock accept failed: {error}"),
                }
            };
            let req = read_request(&mut socket);
            handle(idx, req, socket);
        }
    });
    (client, task)
}

fn respond(mut socket: TcpStream, status: &str, body: &str) {
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn compact_snippet_folds_newlines_and_repeated_whitespace() {
    assert_eq!(
        compact_snippet("  第一行\r\n第二行\t\t   第三行\n\n结尾  "),
        "第一行 第二行 第三行 结尾"
    );
    assert_eq!(compact_snippet("   \r\n\t "), "");
}

#[test]
fn fast_encodes_query_and_reads_deployed_matches() {
    let (client, server) = serve(|request, socket| {
        assert_eq!(
            request.line,
            "GET /api/search?q=%E6%96%87%E6%A1%A3%20a%26b%3F%23%2B%25&mode=fast&limit=30 HTTP/1.1"
        );
        assert!(request.body.is_empty());
        respond(
            socket,
            "200 OK",
            r#"{"query":"文档 a&b?#+%","mode":"fast","matches":[{"id":7,"name":"资料.md","abs_path":"/资料/资料.md","snippet":"原文片段","excel_rows":[]},{"id":9,"abs_path":"/另一份.txt","snippet":null}]}"#,
        );
    });
    let results = client.search(Mode::Fast, "文档 a&b?#+%").unwrap();
    assert!(results.answer.is_none());
    assert!(!results.degraded);
    assert_eq!(results.files.len(), 2);
    assert_eq!(results.files[0].display_name(), "资料.md");
    assert_eq!(results.files[0].snippet.as_deref(), Some("原文片段"));
    assert_eq!(results.files[1].display_name(), "另一份.txt");
    server.join().unwrap();
}

#[test]
fn hybrid_preserves_citation_order_and_ignores_uncited_matches() {
    let (client, server) = serve(|request, socket| {
        assert_eq!(
            request.line,
            "GET /api/search?q=summary&mode=hybrid&limit=30 HTTP/1.1"
        );
        respond(
            socket,
            "200 OK",
            r#"{"query":"summary","mode":"hybrid","matches":[{"id":7,"name":"Document title","abs_path":"/test/a.md"},{"id":8,"abs_path":"/test/uncited.md"}],"answer":"根据原文件总结","sources":["/outside/b.md","/test/a.md","/outside/b.md"],"graph_status":"success"}"#,
        );
    });
    let results = client.search(Mode::Hybrid, "summary").unwrap();
    assert!(!results.degraded);
    assert_eq!(results.graph_status.as_deref(), Some("success"));
    assert_eq!(results.answer.as_deref(), Some("根据原文件总结"));
    assert_eq!(
        results
            .files
            .iter()
            .map(|file| file.abs_path.as_str())
            .collect::<Vec<_>>(),
        ["/outside/b.md", "/test/a.md"]
    );
    assert_eq!(results.files[0].display_name(), "b.md");
    assert_eq!(results.files[1].display_name(), "Document title");
    server.join().unwrap();
}

#[test]
fn hybrid_degraded_keeps_all_matches_and_snippets() {
    let (client, server) = serve(|_, socket| {
        respond(
            socket,
            "200 OK",
            r#"{"query":"q","mode":"hybrid","degraded":true,"graph_status":"degraded_busy","matches":[{"name":"Doc A","abs_path":"/a.md","snippet":"line 1\nline 2"},{"name":"Doc B","abs_path":"/b.md","snippet":"extra match"}],"answer":"fallback summary","sources":["/a.md"]}"#,
        );
    });
    let results = client.search(Mode::Hybrid, "q").unwrap();
    assert!(results.degraded);
    assert_eq!(results.graph_status.as_deref(), Some("degraded_busy"));
    assert_eq!(
        results
            .files
            .iter()
            .map(|f| f.abs_path.as_str())
            .collect::<Vec<_>>(),
        ["/a.md", "/b.md"]
    );
    assert_eq!(results.files[0].snippet.as_deref(), Some("line 1\nline 2"));
    assert_eq!(results.files[1].snippet.as_deref(), Some("extra match"));
    server.join().unwrap();
}

#[test]
fn hybrid_detects_degraded_from_graph_status_alone() {
    let (client, server) = serve(|_, socket| {
        respond(
            socket,
            "200 OK",
            r#"{"mode":"hybrid","graph_status":"degraded_timeout","matches":[{"abs_path":"/only-match.md","snippet":"ctx"}],"sources":[],"answer":"partial"}"#,
        );
    });
    let results = client.search(Mode::Hybrid, "q").unwrap();
    assert!(results.degraded);
    assert_eq!(results.files.len(), 1);
    assert_eq!(results.files[0].abs_path, "/only-match.md");
    server.join().unwrap();
}

#[test]
fn hybrid_accepts_hits_and_source_objects() {
    let (client, server) = serve(|_, socket| {
        respond(
            socket,
            "200 OK",
            r#"{"mode":"hybrid","hits":[{"asset_id":"asset-id","abs_path":"/a.txt"}],"answer":null,"sources":[{"asset_id":3,"abs_path":"/a.txt","name":"Citation"},{"path":"relative.txt"}]}"#,
        );
    });
    let results = client.search(Mode::Hybrid, "q").unwrap();
    assert!(results.answer.is_none());
    assert_eq!(results.files.len(), 1);
    assert_eq!(results.files[0].display_name(), "Citation");
    server.join().unwrap();
}

#[test]
fn scan_posts_exact_path_and_returns_queued_count() {
    let (client, server) = serve(|request, socket| {
        assert_eq!(request.line, "POST /api/scan HTTP/1.1");
        assert_eq!(
            request.content_type.as_deref(),
            Some("application/json; charset=utf-8")
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&request.body).unwrap(),
            serde_json::json!({"paths": ["/Users/Test/资料/\"A & B\""], "async_mode": true})
        );
        respond(
            socket,
            "200 OK",
            r#"{"dry_run":false,"selected":2,"queued":2}"#,
        );
    });
    let queued = client.scan("/Users/Test/资料/\"A & B\"").unwrap();
    assert_eq!(queued, 2);
    server.join().unwrap();
}

#[test]
fn health_parses_deployed_payload_and_status_helpers() {
    let (client, server) = serve(|request, socket| {
        assert_eq!(request.line, "GET /health HTTP/1.1");
        respond(
            socket,
            "200 OK",
            r#"{"status":"ok","assets":820,"queued":0,"active":1,"graph":{"nodes":12439,"edges":15391},"tarmac":{"connected":true,"yielding":true,"active_requests":1,"pressure_level":"normal"},"idle_scan":{"enabled":true,"running":true,"state":"running","status_label":"后台补扫中","pending_estimate":5870}}"#,
        );
    });
    let health = client.health().unwrap();
    assert_eq!(health.status, "ok");
    assert_eq!(health.assets, 820);
    assert_eq!(health.queued, 0);
    assert_eq!(health.active, 1);
    assert!(health.ai_busy());
    assert!(!health.ai_disconnected());
    assert!(health.background_scanning());
    assert!(health.scan_busy());
    server.join().unwrap();
}

#[test]
fn client_never_follows_redirects_net01() {
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    target.set_nonblocking(true).unwrap();
    let target_url = format!("http://{}/should-not-hit", target.local_addr().unwrap());
    let (client, server) = serve(move |_, mut socket| {
        write!(
            socket,
            "HTTP/1.1 302 Found\r\nLocation: {target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });
    assert_eq!(
        client.search(Mode::Fast, "q").unwrap_err(),
        Error::Http(302)
    );
    assert!(
        matches!(target.accept(), Err(ref e) if e.kind() == ErrorKind::WouldBlock),
        "redirect target must never be contacted"
    );
    server.join().unwrap();
}

#[test]
fn errors_cover_offline_timeout_http_status_and_invalid_json() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let client = Client {
        endpoint,
        ..Client::default()
    };
    assert_eq!(client.search(Mode::Fast, "q").unwrap_err(), Error::Offline);
    assert_eq!(client.scan("/offline").unwrap_err(), Error::Offline);
    assert_eq!(client.health().unwrap_err(), Error::Offline);

    let (mut client, server) = serve(|_, mut socket| {
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n").unwrap();
        thread::sleep(Duration::from_millis(220));
    });
    client.ai_timeout = Duration::from_millis(70);
    assert_eq!(
        client.search(Mode::Hybrid, "q").unwrap_err(),
        Error::Timeout
    );
    server.join().unwrap();

    let (client, server) =
        serve(|_, socket| respond(socket, "503 Service Unavailable", r#"{"detail":"busy"}"#));
    assert_eq!(
        client.search(Mode::Hybrid, "q").unwrap_err(),
        Error::Http(503)
    );
    server.join().unwrap();

    let (client, server) = serve(|_, socket| respond(socket, "200 OK", "broken json"));
    assert_eq!(
        client.search(Mode::Fast, "q").unwrap_err(),
        Error::InvalidResponse
    );
    server.join().unwrap();

    let (client, server) = serve(|_, socket| {
        respond(
            socket,
            "200 OK",
            r#"{"dry_run":false,"selected":0,"queued":0}"#,
        )
    });
    assert_eq!(
        client.scan("/unsupported").unwrap_err(),
        Error::NoEligibleFiles
    );
    server.join().unwrap();
}

#[test]
fn fast_and_scan_use_the_short_timeout() {
    let stalled = |_: Request, _socket: TcpStream| thread::sleep(Duration::from_millis(220));
    let (mut fast, fast_server) = serve(stalled);
    let (mut scan, scan_server) = serve(stalled);
    fast.short_timeout = Duration::from_millis(70);
    scan.short_timeout = Duration::from_millis(70);
    assert_eq!(fast.search(Mode::Fast, "q").unwrap_err(), Error::Timeout);
    assert_eq!(scan.scan("/slow").unwrap_err(), Error::Timeout);
    fast_server.join().unwrap();
    scan_server.join().unwrap();
}

fn wait_until_idle(search: &mut Search, client: &Client, context: &egui::Context) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while search.fast.in_flight.is_some() || search.hybrid.in_flight.is_some() {
        assert!(Instant::now() < deadline, "request did not finish");
        search.tick(client, context, Instant::now());
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn fast_debounces_at_120ms_and_discards_results_after_an_edit() {
    assert_eq!(DEBOUNCE, Duration::from_millis(120));
    let (release_old, gated) = mpsc::channel();
    let (client, server) = serve(move |request, socket| {
        assert!(request.line.contains("q=second&"));
        gated.recv_timeout(Duration::from_secs(2)).unwrap();
        respond(socket, "200 OK", r#"{"matches":[{"abs_path":"/old.txt"}]}"#);
    });
    let context = egui::Context::default();
    let now = Instant::now();
    let mut search = Search::default();
    search.set_input(Some(Mode::Fast), "first", now);
    search.tick(&client, &context, now);
    assert!(search.fast.in_flight.is_none());
    search.set_input(Some(Mode::Fast), " second ", now + DEBOUNCE);
    search.tick(&client, &context, now + DEBOUNCE);
    assert!(search.fast.in_flight.is_none());
    search.tick(&client, &context, now + DEBOUNCE * 2);
    assert!(search.fast.in_flight.is_some());
    search.set_input(Some(Mode::Fast), "", Instant::now());
    release_old.send(()).unwrap();
    wait_until_idle(&mut search, &client, &context);
    assert!(search.result(Mode::Fast).is_none());
    assert!(!search.loading(Mode::Fast));
    server.join().unwrap();
}

#[test]
fn fast_enter_skips_debounce_and_bypasses_cache_on_refresh() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let (client, server) = serve_many(2, move |idx, request, socket| {
        assert!(request.line.contains("q=alpha&mode=fast"));
        hits_clone.fetch_add(1, Ordering::SeqCst);
        let body = if idx == 0 {
            r#"{"matches":[{"abs_path":"/v1.txt"}]}"#
        } else {
            r#"{"matches":[{"abs_path":"/v2.txt"}]}"#
        };
        respond(socket, "200 OK", body);
    });
    let context = egui::Context::default();
    let now = Instant::now();
    let mut search = Search::default();
    search.set_input(Some(Mode::Fast), "alpha", now);
    // Enter skips debounce immediately at `now` (0ms instead of waiting 120ms)
    assert!(search.submit_mode(Mode::Fast, now, true));
    search.tick(&client, &context, now);
    assert!(search.fast.in_flight.is_some());
    wait_until_idle(&mut search, &client, &context);
    assert_eq!(
        search.result(Mode::Fast).unwrap().as_ref().unwrap().files[0].abs_path,
        "/v1.txt"
    );

    // Clearing and re-typing "alpha" hits in-memory cache at 0ms without a network request
    search.set_input(Some(Mode::Fast), "", now);
    assert!(search.result(Mode::Fast).is_none());
    search.set_input(Some(Mode::Fast), "alpha", now);
    assert!(!search.loading(Mode::Fast));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        search.result(Mode::Fast).unwrap().as_ref().unwrap().files[0].abs_path,
        "/v1.txt"
    );

    // Explicit Enter refreshes and bypasses cache
    assert!(search.submit_mode(Mode::Fast, now, true));
    search.tick(&client, &context, now);
    wait_until_idle(&mut search, &client, &context);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        search.result(Mode::Fast).unwrap().as_ref().unwrap().files[0].abs_path,
        "/v2.txt"
    );
    server.join().unwrap();
}

#[test]
fn cache_is_bounded_and_skips_degraded_results() {
    let mut search = Search::default();
    for i in 0..(CACHE_CAPACITY + 5) {
        search.cache_insert(
            Mode::Fast,
            format!("q{i}"),
            Results {
                files: vec![],
                answer: None,
                degraded: false,
                graph_status: None,
            },
        );
    }
    assert_eq!(search.cache.len(), CACHE_CAPACITY);
    // Oldest entries (q0..q4) evicted; newest retained
    assert!(search.cache_get(Mode::Fast, "q0").is_none());
    assert!(search.cache_get(Mode::Fast, "q28").is_some());

    // Degraded hybrid result must not enter cache
    search.cache_insert(
        Mode::Hybrid,
        "busy-q".into(),
        Results {
            files: vec![],
            answer: Some("fallback".into()),
            degraded: true,
            graph_status: Some("degraded_busy".into()),
        },
    );
    assert!(search.cache_get(Mode::Hybrid, "busy-q").is_none());
}

#[test]
fn hybrid_keeps_answer_across_edits_and_mode_switches() {
    let (client, server) = serve(|_, socket| {
        respond(
            socket,
            "200 OK",
            r#"{"matches":[],"sources":["/doc.md"],"answer":"persisted answer","graph_status":"success"}"#,
        );
    });
    let context = egui::Context::default();
    let now = Instant::now();
    let mut search = Search::default();
    search.set_input(Some(Mode::Hybrid), "first question", now);
    search.submit_mode(Mode::Hybrid, now, false);
    search.tick(&client, &context, now);
    wait_until_idle(&mut search, &client, &context);

    // Edit hybrid input and switch across modes: existing answer must NOT evaporate
    search.set_input(Some(Mode::Hybrid), "second draft not yet submitted", now);
    assert!(!search.loading(Mode::Hybrid));
    assert_eq!(
        search.result(Mode::Hybrid).unwrap().as_ref().unwrap().answer.as_deref(),
        Some("persisted answer")
    );
    search.set_input(None, "", now);
    search.set_input(Some(Mode::Fast), "fast query", now);
    search.set_input(Some(Mode::Hybrid), "second draft not yet submitted", now);
    assert_eq!(
        search.result(Mode::Hybrid).unwrap().as_ref().unwrap().answer.as_deref(),
        Some("persisted answer")
    );
    server.join().unwrap();
}

#[test]
fn cancel_unblocks_hybrid_slot_immediately_for_new_question() {
    let (release_first, gated_first) = mpsc::channel();
    let (slow_client, slow_server) = serve(move |_, socket| {
        let _ = gated_first.recv_timeout(Duration::from_secs(2));
        respond(
            socket,
            "200 OK",
            r#"{"matches":[],"sources":[],"answer":"stale cancelled answer"}"#,
        );
    });
    let (fast_ai_client, fast_ai_server) = serve(|request, socket| {
        assert!(request.line.contains("q=new%20question&mode=hybrid"));
        respond(
            socket,
            "200 OK",
            r#"{"matches":[],"sources":[],"answer":"fresh answer"}"#,
        );
    });
    let context = egui::Context::default();
    let t0 = Instant::now();
    let mut search = Search::default();
    search.set_input(Some(Mode::Hybrid), "slow question", t0);
    search.submit_mode(Mode::Hybrid, t0, false);
    search.tick(&slow_client, &context, t0);
    assert!(search.loading(Mode::Hybrid));
    assert_eq!(
        search.elapsed(Mode::Hybrid, t0 + Duration::from_secs(5)),
        Some(Duration::from_secs(5))
    );

    // Cancel must immediately clear loading and free the slot
    assert!(search.cancel(Mode::Hybrid));
    assert!(!search.loading(Mode::Hybrid));
    assert!(search.elapsed(Mode::Hybrid, Instant::now()).is_none());

    // Immediately ask a brand-new question BEFORE the cancelled request finishes
    let t1 = Instant::now();
    search.set_input(Some(Mode::Hybrid), "new question", t1);
    assert!(search.submit_mode(Mode::Hybrid, t1, false));
    search.tick(&fast_ai_client, &context, t1);
    wait_until_idle(&mut search, &fast_ai_client, &context);
    assert_eq!(
        search.result(Mode::Hybrid).unwrap().as_ref().unwrap().answer.as_deref(),
        Some("fresh answer")
    );

    // Even after the cancelled server finally responds, it cannot overwrite the fresh answer
    let _ = release_first.send(());
    slow_server.join().unwrap();
    fast_ai_server.join().unwrap();
    search.tick(&fast_ai_client, &context, Instant::now());
    assert_eq!(
        search.result(Mode::Hybrid).unwrap().as_ref().unwrap().answer.as_deref(),
        Some("fresh answer")
    );
}

#[test]
fn late_fast_results_do_not_overwrite_newer_explicit_ai_results() {
    let (release_fast, gated) = mpsc::channel();
    let (fast, fast_server) = serve(move |_, socket| {
        gated.recv_timeout(Duration::from_secs(2)).unwrap();
        respond(socket, "200 OK", r#"{"matches":[{"abs_path":"/old.txt"}]}"#);
    });
    let (hybrid, hybrid_server) = serve(|request, socket| {
        assert!(request.line.contains("q=question&mode=hybrid"));
        respond(
            socket,
            "200 OK",
            r#"{"matches":[],"sources":[],"answer":"current"}"#,
        );
    });
    let context = egui::Context::default();
    let now = Instant::now();
    let mut search = Search::default();
    search.set_input(Some(Mode::Fast), "old query", now - DEBOUNCE);
    search.tick(&fast, &context, now);
    search.set_input(Some(Mode::Hybrid), "question", now);
    search.tick(&hybrid, &context, now + DEBOUNCE);
    assert!(search.hybrid.in_flight.is_none());
    search.submit_mode(Mode::Hybrid, now, false);
    search.tick(&hybrid, &context, now);
    hybrid_server.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while search.result(Mode::Hybrid).is_none() {
        assert!(Instant::now() < deadline, "AI response did not arrive");
        search.tick(&hybrid, &context, Instant::now());
        thread::sleep(Duration::from_millis(1));
    }
    release_fast.send(()).unwrap();
    wait_until_idle(&mut search, &hybrid, &context);
    assert_eq!(
        search
            .result(Mode::Hybrid)
            .unwrap()
            .as_ref()
            .unwrap()
            .answer
            .as_deref(),
        Some("current")
    );
    fast_server.join().unwrap();
}

#[test]
fn fast_cancel_stays_idle_across_repeated_set_input_until_edit_or_submit() {
    let now = Instant::now();
    let mut search = Search::default();
    search.set_input(Some(Mode::Fast), "alpha", now);
    assert!(search.loading(Mode::Fast));
    assert!(search.cancel(Mode::Fast));
    assert!(!search.loading(Mode::Fast));
    assert!(search.fast.due.is_none());

    // Repeated set_input with the unchanged query must NOT re-arm debounce
    for step in 1..=5 {
        search.set_input(
            Some(Mode::Fast),
            "alpha",
            now + Duration::from_millis(step * 20),
        );
        assert!(!search.loading(Mode::Fast));
        assert!(search.fast.due.is_none());
    }

    // Editing the query un-cancels and schedules debounce
    search.set_input(Some(Mode::Fast), "alpha2", now + Duration::from_millis(200));
    assert!(search.loading(Mode::Fast));
    assert!(search.fast.due.is_some());

    // Cancelling again and explicitly submitting (Enter) un-cancels immediately
    assert!(search.cancel(Mode::Fast));
    assert!(!search.loading(Mode::Fast));
    assert!(search.submit_mode(Mode::Fast, now + Duration::from_millis(250), true));
    assert!(search.loading(Mode::Fast));
    assert_eq!(search.fast.due, Some(now + Duration::from_millis(250)));
}

#[test]
fn hybrid_bypass_cache_clears_existing_in_flight_and_dispatches_immediately() {
    let (release_slow, gated_slow) = mpsc::channel();
    let (slow_client, slow_server) = serve(move |_, socket| {
        let _ = gated_slow.recv_timeout(Duration::from_secs(2));
        respond(
            socket,
            "200 OK",
            r#"{"matches":[],"sources":[],"answer":"stale slow answer"}"#,
        );
    });
    let (fresh_client, fresh_server) = serve(|request, socket| {
        assert!(request.line.contains("q=same%20question&mode=hybrid"));
        respond(
            socket,
            "200 OK",
            r#"{"matches":[],"sources":[],"answer":"fresh replacement answer"}"#,
        );
    });
    let context = egui::Context::default();
    let t0 = Instant::now();
    let mut search = Search::default();
    search.set_input(Some(Mode::Hybrid), "same question", t0);
    assert!(search.submit_mode(Mode::Hybrid, t0, false));
    search.tick(&slow_client, &context, t0);
    assert!(search.loading(Mode::Hybrid));
    assert!(search.hybrid.in_flight.is_some());

    // Force-submitting with bypass_cache=true while slow_client is still in-flight
    // must clear the old slot and dispatch the fresh request immediately without deadlocking.
    let t1 = Instant::now();
    assert!(search.submit_mode(Mode::Hybrid, t1, true));
    assert!(search.hybrid.in_flight.is_none());
    search.tick(&fresh_client, &context, t1);
    assert!(search.hybrid.in_flight.is_some());
    wait_until_idle(&mut search, &fresh_client, &context);
    assert_eq!(
        search
            .result(Mode::Hybrid)
            .unwrap()
            .as_ref()
            .unwrap()
            .answer
            .as_deref(),
        Some("fresh replacement answer")
    );

    let _ = release_slow.send(());
    slow_server.join().unwrap();
    fresh_server.join().unwrap();
    search.tick(&fresh_client, &context, Instant::now());
    assert_eq!(
        search
            .result(Mode::Hybrid)
            .unwrap()
            .as_ref()
            .unwrap()
            .answer
            .as_deref(),
        Some("fresh replacement answer")
    );
}
