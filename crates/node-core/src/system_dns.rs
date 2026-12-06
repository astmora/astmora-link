//! Routes the host's own DNS traffic into the built-in resolver while an exit is active.
//!
//! Nothing here edits the system's resolver configuration. Four `nat/OUTPUT` rules send every UDP
//! and TCP query for port 53 that is bound for a non-loopback address to the resolver's loopback
//! port; deleting the rules puts the host back exactly as it was. The resolver's own plain-DNS
//! queries to the host's original resolvers carry a socket mark that the rules let through.

/// Loopback port the resolver prefers. `5353` would be the obvious choice, but that is mDNS
/// and Avahi holds it on most desktops.
pub use astmora_control_proto::DEFAULT_LOCAL_DNS_PORT as LOCAL_DNS_PORT;

/// fwmark on the resolver's own plain-DNS packets.
pub const DNS_UPSTREAM_MARK: u32 = 0x4d4c;

/// Identifies the rules as ours, so only they are ever deleted.
const TAG: &str = "astmora-link-dns";

/// Installs the redirect for `port`; dropping the value removes it again.
pub struct SystemDnsTakeover {
    port: u16,
}

impl SystemDnsTakeover {
    /// Whether this host has the NAT table the redirect needs.
    pub fn supported() -> bool {
        run(&["-t", "nat", "-S", "OUTPUT"]).is_ok()
    }

    pub fn install(port: u16) -> std::io::Result<Self> {
        remove_rules();
        for args in install_args(port) {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Err(err) = run(&args) {
                remove_rules();
                return Err(err);
            }
        }
        Ok(Self { port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn remove(&mut self) {
        remove_rules();
    }
}

impl Drop for SystemDnsTakeover {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Deletes every redirect rule of ours, whatever port it points at. A node that was killed
/// cannot clean up after itself, so the next one does it before installing its own.
pub fn remove_rules() {
    let Ok(output) = run(&["-t", "nat", "-S", "OUTPUT"]) else {
        return;
    };
    for line in String::from_utf8_lossy(&output.stdout).lines().filter(|l| l.contains(TAG)) {
        let mut args = vec!["-t", "nat", "-D"];
        args.extend(
            line.split_whitespace()
                .skip(1)
                .map(|token| token.trim_matches('"')),
        );
        let _ = run(&args);
    }
}

/// The rules in installation order: the two letting marked traffic through have to sit in front
/// of the two redirecting everything else.
fn install_args(port: u16) -> [Vec<String>; 4] {
    rule_specs(port).map(|rule| {
        let mut args: Vec<String> = ["-t", "nat", "-A", "OUTPUT"].map(String::from).to_vec();
        args.extend(rule);
        args
    })
}

fn rule_specs(port: u16) -> [Vec<String>; 4] {
    let mark = format!("0x{DNS_UPSTREAM_MARK:x}");
    let to_ports = port.to_string();
    [
        passthrough("udp", &mark),
        passthrough("tcp", &mark),
        redirect("udp", &to_ports),
        redirect("tcp", &to_ports),
    ]
}

fn passthrough(proto: &str, mark: &str) -> Vec<String> {
    owned(&[
        "-p", proto, "--dport", "53", "-m", "mark", "--mark", mark,
    ])
    .into_iter()
    .chain(tagged("RETURN"))
    .collect()
}

fn redirect(proto: &str, to_ports: &str) -> Vec<String> {
    owned(&["-p", proto, "--dport", "53", "!", "-d", "127.0.0.0/8"])
        .into_iter()
        .chain(tagged("REDIRECT"))
        .chain(["--to-ports".into(), to_ports.into()])
        .collect()
}

fn tagged(target: &str) -> [String; 6] {
    [
        "-m".into(),
        "comment".into(),
        "--comment".into(),
        TAG.into(),
        "-j".into(),
        target.into(),
    ]
}

fn owned(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

fn run(args: &[&str]) -> std::io::Result<std::process::Output> {
    let output = std::process::Command::new("iptables").args(args).output()?;
    if output.status.success() {
        return Ok(output);
    }
    let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
    // Deleting a rule that is not there is the wanted end state, not a failure.
    let missing = args.iter().any(|arg| *arg == "-D")
        && (message.contains("Bad rule") || message.contains("does a matching rule exist"));
    if missing {
        return Ok(output);
    }
    Err(std::io::Error::other(format!(
        "iptables {}: {message}",
        args.join(" ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_traffic_passes_before_the_redirects_and_loopback_is_left_alone() {
        let rules = rule_specs(LOCAL_DNS_PORT);
        let joined: Vec<String> = rules.iter().map(|rule| rule.join(" ")).collect();
        assert_eq!(
            joined[0],
            "-p udp --dport 53 -m mark --mark 0x4d4c -m comment --comment astmora-link-dns -j RETURN"
        );
        assert!(joined[1].starts_with("-p tcp --dport 53 -m mark --mark 0x4d4c"));
        assert!(joined[1].ends_with("-j RETURN"));
        assert_eq!(
            joined[2],
            "-p udp --dport 53 ! -d 127.0.0.0/8 -m comment --comment astmora-link-dns -j REDIRECT --to-ports 15353"
        );
        assert!(joined[3].starts_with("-p tcp --dport 53 ! -d 127.0.0.0/8"));
        assert!(joined[3].ends_with("-j REDIRECT --to-ports 15353"));
    }

    #[test]
    fn every_installed_rule_names_the_output_chain() {
        let chain = ["-t", "nat", "-A", "OUTPUT"].map(String::from);
        for args in install_args(LOCAL_DNS_PORT) {
            assert_eq!(args[..4], chain);
        }
        assert_eq!(
            install_args(LOCAL_DNS_PORT)[2],
            [
                "-t", "nat", "-A", "OUTPUT", "-p", "udp", "--dport", "53", "!", "-d",
                "127.0.0.0/8", "-m", "comment", "--comment", "astmora-link-dns", "-j",
                "REDIRECT", "--to-ports", "15353",
            ]
            .map(String::from)
        );
    }

    #[test]
    fn rule_line_round_trips_into_a_delete() {
        let line = "-A OUTPUT -p udp -m udp --dport 53 -m comment --comment \"astmora-link-dns\" -j RETURN";
        let mut args = vec!["-t", "nat", "-D"];
        args.extend(
            line.split_whitespace()
                .skip(1)
                .map(|token| token.trim_matches('"')),
        );
        assert_eq!(
            args,
            [
                "-t", "nat", "-D", "OUTPUT", "-p", "udp", "-m", "udp", "--dport", "53", "-m",
                "comment", "--comment", "astmora-link-dns", "-j", "RETURN"
            ]
        );
    }
}
