//! A tiny stand-in for Immich, for tests: `cargo run --example mock_immich -- PORT`.
//! GET /dump shows its albums, POST /upload adds a photo by checksum.
#[path = "../tests/mock/mod.rs"]
mod mock;

fn main() {
    let port = std::env::args().nth(1).expect("port");
    let mock = mock::Mock::start(&format!("127.0.0.1:{port}"));
    println!("{}", mock.url);
    loop {
        std::thread::park();
    }
}
