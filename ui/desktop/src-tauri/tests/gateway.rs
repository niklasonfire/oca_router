use oca_router_desktop::Gateway;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

#[test]
fn reads_the_proxy_overview_at_the_selected_address_with_the_gateway_token() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let lines: Vec<_> = BufReader::new(&stream)
            .lines()
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        assert_eq!(lines[0], "GET /proxies HTTP/1.1");
        assert!(
            lines
                .iter()
                .any(|line| line.eq_ignore_ascii_case("Authorization: Bearer test-token"))
        );
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n[]",
            )
            .unwrap();
    });

    let gateway = Gateway::new(&address, "test-token").unwrap();
    let response = gateway.proxies().unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, "[]");
    server.join().unwrap();
}
