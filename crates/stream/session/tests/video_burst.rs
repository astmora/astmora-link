//! The decoder may be busy while a full near-limit AU arrives. Do not lose
//! reference shards merely because the OS default receive buffer is small.
use session::{Transport, UdpTransport};
use std::{io, net::UdpSocket, time::Duration};

fn assert_video_burst(mut receiver: UdpTransport, sender: UdpSocket) {
    const PACKETS: u32 = 240;
    receiver
        .set_read_timeout(Duration::from_millis(100))
        .unwrap();
    let destination =
        std::net::SocketAddr::from(([127, 0, 0, 1], receiver.local_addr().unwrap().port()));
    // No receive until the whole burst is queued: models synchronous decode.
    for id in 0..PACKETS {
        let mut packet = [0u8; 1236];
        packet[..4].copy_from_slice(&id.to_le_bytes());
        sender.send_to(&packet, destination).unwrap();
    }
    let mut count = 0;
    let mut packet = [0u8; 2048];
    loop {
        match receiver.recv_packet(&mut packet) {
            Ok(n) => {
                assert_eq!(n, 1236);
                assert_eq!(u32::from_le_bytes(packet[..4].try_into().unwrap()), count);
                count += 1;
                if count == PACKETS {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(e) => panic!("receive burst: {e}"),
        }
    }
    assert_eq!(count, PACKETS, "video AU burst overflowed receive queue");
}

#[test]
fn host_socket_keeps_video_sized_burst() {
    let receiver = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    assert_video_burst(receiver, sender);
}

#[test]
fn viewer_socket_keeps_video_sized_burst() {
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let receiver = UdpTransport::connect(sender.local_addr().unwrap(), 1).unwrap();
    assert_video_burst(receiver, sender);
}
