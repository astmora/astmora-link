use session::{Transport, UdpTransport};
use std::{io, net::UdpSocket, time::Duration};

fn local(receiver: &UdpTransport) -> std::net::SocketAddr {
    ([127, 0, 0, 1], receiver.local_addr().unwrap().port()).into()
}

#[test]
fn send_counts_submission_injection_and_errors_separately() {
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut sender = UdpTransport::bind_local("127.0.0.1:0", 123).unwrap();
    assert!(sender.send_packet(b"error").is_err());
    sender.learn_peer(peer.local_addr().unwrap());
    sender.send_packet(b"submitted").unwrap();
    sender.configure_loss(1000, 0);
    sender.send_packet(b"injected").unwrap();
    // Directed handshake sends deliberately bypass injection, but count traffic.
    sender
        .send_packet_to(b"direct", peer.local_addr().unwrap())
        .unwrap();
    let c = sender.counters();
    assert_eq!(c.send_attempt_packets, 4);
    assert_eq!(c.send_attempt_bytes, 28);
    assert_eq!(c.send_submitted_packets, 2);
    assert_eq!(c.send_submitted_bytes, 15);
    assert_eq!(c.send_injected_packets, 1);
    assert_eq!(c.send_injected_bytes, 8);
    assert_eq!(c.send_error_packets, 1);
    println!("traffic_evidence={}", serde_json::to_string(&c).unwrap());
    sender.reset_counters();
    assert_eq!(sender.counters().send_attempt_packets, 0);
}

#[test]
fn receive_counts_socket_injection_and_delivery_on_both_apis() {
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut receiver = UdpTransport::connect(sender.local_addr().unwrap(), 321).unwrap();
    receiver
        .set_read_timeout(Duration::from_millis(30))
        .unwrap();
    let mut buf = [0; 128];
    for from_api in [false, true] {
        receiver.reset_counters();
        receiver.configure_loss(0, 1000);
        for _ in 0..16 {
            sender.send_to(b"dropped", local(&receiver)).unwrap();
        }
        let error = if from_api {
            receiver.recv_packet_from(&mut buf).unwrap_err()
        } else {
            receiver.recv_packet(&mut buf).unwrap_err()
        };
        assert!(matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        receiver.configure_loss(0, 0);
        sender.send_to(b"kept", local(&receiver)).unwrap();
        if from_api {
            assert_eq!(receiver.recv_packet_from(&mut buf).unwrap().0, 4);
        } else {
            assert_eq!(receiver.recv_packet(&mut buf).unwrap(), 4);
        }
        let c = receiver.counters();
        assert_eq!(c.recv_socket_packets, 17);
        assert_eq!(c.recv_socket_bytes, 116);
        assert_eq!(c.recv_injected_packets, 16);
        assert_eq!(c.recv_injected_bytes, 112);
        assert_eq!(c.recv_delivered_packets, 1);
        assert_eq!(c.recv_delivered_bytes, 4);
        println!("traffic_evidence={}", serde_json::to_string(&c).unwrap());
    }
}
