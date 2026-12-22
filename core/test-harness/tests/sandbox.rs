//! The harness must not leave a conductor behind.

use hctk_test_harness::Sandbox;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::mpsc::channel;

#[test]
fn a_panicking_test_takes_its_conductor_with_it() {
    let (send, receive) = channel();
    let test = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let sandbox = Sandbox::start().await.unwrap();
            let ports = [sandbox.admin_port(), sandbox.app_port()];
            for port in ports {
                TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            }
            send.send((ports, sandbox.path().to_owned())).unwrap();
            panic!("on purpose");
        });
    });
    assert!(test.join().is_err());
    let (ports, path) = receive.recv().expect("the sandbox started");
    for port in ports {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("the port is free");
    }
    assert!(!path.exists(), "{} is left over", path.display());
}
