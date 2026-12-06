/// Direction of an IPv4 packet observed at the OS TUN boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunPacketDir {
    /// Outbound from the local OS into `TunRouter`.
    Egress,
    /// Inbound from `PeerLink`, Split DNS, or `DirectBypassStack` back to the local OS.
    Ingress,
}

/// Zero-overhead optional packet tap mounted on `TunRouter` for live PCAP/flow recording.
pub trait PacketTap: Send + Sync {
    fn is_active(&self) -> bool;
    fn on_packet(&self, dir: TunPacketDir, pkt: &[u8]);
}
