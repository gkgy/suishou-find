use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
};

struct Request {
    line: String,
    content_type: Option<String>,
    body: String,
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
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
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
        handle(
            Request {
                line: line.trim_end().to_owned(),
                content_type,
                body: String::from_utf8(body).unwrap(),
            },
            socket,
        );
    });
    (client, task)
}

fn respond(mut socket: TcpStream, status: &str, body: &str) {
    write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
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
fn scan_posts_exact_path_and_enables_async_processing() {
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
    client.scan("/Users/Test/资料/\"A & B\"").unwrap();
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
    while search.fast.is_some() || search.hybrid.is_some() {
        assert!(Instant::now() < deadline, "request did not finish");
        search.tick(client, context, Instant::now());
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn fast_debounces_and_discards_results_after_an_edit() {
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
    assert!(search.fast.is_none());
    search.set_input(Some(Mode::Fast), " second ", now + DEBOUNCE);
    search.tick(&client, &context, now + DEBOUNCE);
    assert!(search.fast.is_none());
    search.tick(&client, &context, now + DEBOUNCE * 2);
    assert!(search.fast.is_some());
    search.set_input(Some(Mode::Fast), "", Instant::now());
    release_old.send(()).unwrap();
    wait_until_idle(&mut search, &client, &context);
    assert!(search.result.is_none());
    assert!(!search.loading());
    server.join().unwrap();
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
    assert!(search.hybrid.is_none());
    search.submit(now);
    search.tick(&hybrid, &context, now);
    hybrid_server.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while search.result.is_none() {
        assert!(Instant::now() < deadline, "AI response did not arrive");
        search.tick(&hybrid, &context, Instant::now());
        thread::sleep(Duration::from_millis(1));
    }
    release_fast.send(()).unwrap();
    wait_until_idle(&mut search, &hybrid, &context);
    assert_eq!(
        search.result.unwrap().unwrap().answer.as_deref(),
        Some("current")
    );
    fast_server.join().unwrap();
}
