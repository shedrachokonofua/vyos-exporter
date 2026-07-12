//! Compiled operation table.
//! All executable, socket, and procfs paths are restricted to this file.

/// The kind of local source execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// Execute a shell command.
    Command {
        argv: &'static [&'static str],
        privileged: bool,
    },
    /// Read a file directly.
    File { path: &'static str },
    /// Retrieve file metadata (size, mtime) without reading contents.
    FileStat { path: &'static str },
    /// Connect to a Unix domain socket, write a request, and read to EOF.
    UnixJson {
        socket: &'static str,
        request: &'static str,
    },
    /// Run statvfs on a path.
    Statvfs,
}

/// Metadata and kind of an operation.
#[derive(Debug, Clone, Copy)]
pub struct Operation {
    pub name: &'static str,
    pub kind: OpKind,
    pub max_output_bytes: usize,
    pub parser_version: u32,
    pub compat: &'static str,
}

// --- Operations ---

pub static IP_LINK: Operation = Operation {
    name: "ip_link",
    kind: OpKind::Command {
        argv: &["/usr/sbin/ip", "-d", "-s", "-j", "link", "show"],
        privileged: false,
    },
    max_output_bytes: 4 * 1024 * 1024,
    parser_version: 1,
    compat: "iproute2 6.x",
};

pub static IP_ADDR: Operation = Operation {
    name: "ip_addr",
    kind: OpKind::Command {
        argv: &["/usr/sbin/ip", "-j", "addr", "show"],
        privileged: false,
    },
    max_output_bytes: 4 * 1024 * 1024,
    parser_version: 1,
    compat: "iproute2 6.x",
};

pub static IP_ROUTE_V4: Operation = Operation {
    name: "ip_route_v4",
    kind: OpKind::Command {
        argv: &["/usr/sbin/ip", "-j", "-4", "route", "show", "table", "main"],
        privileged: false,
    },
    max_output_bytes: 8 * 1024 * 1024,
    parser_version: 1,
    compat: "iproute2 6.x",
};

pub static IP_ROUTE_V6: Operation = Operation {
    name: "ip_route_v6",
    kind: OpKind::Command {
        argv: &["/usr/sbin/ip", "-j", "-6", "route", "show", "table", "main"],
        privileged: false,
    },
    max_output_bytes: 8 * 1024 * 1024,
    parser_version: 1,
    compat: "iproute2 6.x",
};

pub static IP_NEIGH: Operation = Operation {
    name: "ip_neigh",
    kind: OpKind::Command {
        argv: &["/usr/sbin/ip", "-j", "neigh", "show"],
        privileged: false,
    },
    max_output_bytes: 8 * 1024 * 1024,
    parser_version: 1,
    compat: "iproute2 6.x",
};

pub static DHCP_LEASES_V4: Operation = Operation {
    name: "dhcp_leases_v4",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/dhcp.py",
            "show_server_leases",
            "--family",
            "inet",
            "--raw",
        ],
        privileged: false,
    },
    max_output_bytes: 16 * 1024 * 1024,
    parser_version: 1,
    compat: "VyOS 2025.08-rolling",
};

pub static DHCP_POOLS_V4: Operation = Operation {
    name: "dhcp_pools_v4",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/dhcp.py",
            "show_server_pool_statistics",
            "--family",
            "inet",
            "--raw",
        ],
        privileged: false,
    },
    max_output_bytes: 1024 * 1024,
    parser_version: 1,
    compat: "VyOS 2025.08-rolling",
};

pub static DHCP_STATIC_V4: Operation = Operation {
    name: "dhcp_static_v4",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/dhcp.py",
            "show_server_static_mappings",
            "--family",
            "inet",
            "--raw",
        ],
        privileged: false,
    },
    max_output_bytes: 4 * 1024 * 1024,
    parser_version: 1,
    compat: "VyOS 2025.08-rolling",
};

pub static KEA_STATS_V4: Operation = Operation {
    name: "kea_stats_v4",
    kind: OpKind::Command {
        argv: &["/usr/libexec/vyos-exporter/kea-helper", "statistics"],
        privileged: true,
    },
    max_output_bytes: 8 * 1024 * 1024,
    parser_version: 1,
    compat: "Kea 2.x via kea-helper",
};

pub static NFT_VYOS_FILTER: Operation = Operation {
    name: "nft_vyos_filter",
    kind: OpKind::Command {
        argv: &[
            "/usr/sbin/nft",
            "--json",
            "list",
            "table",
            "ip",
            "vyos_filter",
        ],
        privileged: true,
    },
    max_output_bytes: 16 * 1024 * 1024,
    parser_version: 1,
    compat: "nftables H2 H2026",
};

pub static NFT_VYOS_FILTER6: Operation = Operation {
    name: "nft_vyos_filter6",
    kind: OpKind::Command {
        argv: &[
            "/usr/sbin/nft",
            "--json",
            "list",
            "table",
            "ip6",
            "vyos_filter",
        ],
        privileged: true,
    },
    max_output_bytes: 16 * 1024 * 1024,
    parser_version: 1,
    compat: "nftables H2 H2026",
};

pub static NAT_SOURCE_STATS: Operation = Operation {
    name: "nat_source_stats",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/nat.py",
            "show_statistics",
            "--direction",
            "source",
            "--family",
            "inet",
            "--raw",
        ],
        privileged: true,
    },
    max_output_bytes: 4 * 1024 * 1024,
    parser_version: 1,
    compat: "VyOS nat.py",
};

pub static NAT_DEST_STATS: Operation = Operation {
    name: "nat_dest_stats",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/nat.py",
            "show_statistics",
            "--direction",
            "destination",
            "--family",
            "inet",
            "--raw",
        ],
        privileged: true,
    },
    max_output_bytes: 4 * 1024 * 1024,
    parser_version: 1,
    compat: "VyOS nat.py",
};

pub static CONNTRACK_COUNT: Operation = Operation {
    name: "conntrack_count",
    kind: OpKind::File {
        path: "/proc/sys/net/netfilter/nf_conntrack_count",
    },
    max_output_bytes: 64,
    parser_version: 1,
    compat: "Linux procfs",
};

pub static CONNTRACK_MAX: Operation = Operation {
    name: "conntrack_max",
    kind: OpKind::File {
        path: "/proc/sys/net/netfilter/nf_conntrack_max",
    },
    max_output_bytes: 64,
    parser_version: 1,
    compat: "Linux procfs",
};

pub static CONNTRACK_STATS: Operation = Operation {
    name: "conntrack_stats",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/conntrack.py",
            "show_statistics",
            "--raw",
        ],
        privileged: false, // flip to true if permission fails on router
    },
    max_output_bytes: 1024 * 1024,
    parser_version: 1,
    compat: "VyOS conntrack.py",
};

pub static SYSTEMCTL_SHOW: Operation = Operation {
    name: "systemctl_show",
    kind: OpKind::Command {
        argv: &[
            "/usr/bin/systemctl",
            "show",
            "--no-pager",
            "--property=Id,LoadState,ActiveState,SubState,NRestarts,ActiveEnterTimestampMonotonic,ExecMainStartTimestamp",
            "--",
        ],
        privileged: false,
    },
    max_output_bytes: 1024 * 1024,
    parser_version: 1,
    compat: "systemd 250+",
};

pub static SURICATA_COUNTERS: Operation = Operation {
    name: "suricata_counters",
    kind: OpKind::Command {
        argv: &[
            "/usr/bin/suricatasc",
            "-c",
            "dump-counters",
            "/run/suricata/suricata.socket",
        ],
        privileged: true,
    },
    max_output_bytes: 8 * 1024 * 1024,
    parser_version: 1,
    compat: "Suricata Unix Socket API",
};

pub static SURICATA_RULESET_STATS: Operation = Operation {
    name: "suricata_ruleset_stats",
    kind: OpKind::Command {
        argv: &[
            "/usr/bin/suricatasc",
            "-c",
            "ruleset-stats",
            "/run/suricata/suricata.socket",
        ],
        privileged: true,
    },
    max_output_bytes: 1024 * 1024,
    parser_version: 1,
    compat: "Suricata Unix Socket API",
};

pub static SURICATA_IFACE_STAT: Operation = Operation {
    name: "suricata_iface_stat",
    kind: OpKind::Command {
        argv: &["/usr/bin/suricatasc", "-c"],
        // Takes run_with_args with values like ["iface-stat <interface>", "/run/suricata/suricata.socket"]
        privileged: true,
    },
    max_output_bytes: 1024 * 1024,
    parser_version: 1,
    compat: "Suricata Unix Socket API",
};

pub static SURICATA_EVE_STAT: Operation = Operation {
    name: "suricata_eve_stat",
    kind: OpKind::FileStat {
        path: "/var/log/suricata/eve.json",
    },
    max_output_bytes: 1024, // metadata only
    parser_version: 1,
    compat: "Linux stat mtime",
};

pub static NTP_TRACKING: Operation = Operation {
    name: "ntp_tracking",
    kind: OpKind::Command {
        argv: &["/usr/libexec/vyos/op_mode/ntp.py", "show_tracking", "--raw"],
        privileged: false,
    },
    max_output_bytes: 64 * 1024,
    parser_version: 1,
    compat: "VyOS chrony integration",
};

pub static NTP_SOURCES: Operation = Operation {
    name: "ntp_sources",
    kind: OpKind::Command {
        argv: &["/usr/libexec/vyos/op_mode/ntp.py", "show_sources", "--raw"],
        privileged: false,
    },
    max_output_bytes: 256 * 1024,
    parser_version: 1,
    compat: "VyOS chrony integration",
};

pub static ROUTE_SUMMARY_V4: Operation = Operation {
    name: "route_summary_v4",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/route.py",
            "show_summary",
            "--family",
            "inet",
            "--raw",
        ],
        privileged: false,
    },
    max_output_bytes: 256 * 1024,
    parser_version: 1,
    compat: "VyOS route.py FRR integration",
};

pub static ROUTE_SUMMARY_V6: Operation = Operation {
    name: "route_summary_v6",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/route.py",
            "show_summary",
            "--family",
            "inet6",
            "--raw",
        ],
        privileged: false,
    },
    max_output_bytes: 256 * 1024,
    parser_version: 1,
    compat: "VyOS route.py FRR integration",
};

pub static DNS_FORWARDING_STATS: Operation = Operation {
    name: "dns_forwarding_stats",
    kind: OpKind::Command {
        argv: &[
            "/usr/libexec/vyos/op_mode/dns.py",
            "show_forwarding_statistics",
            "--raw",
        ],
        privileged: false,
    },
    max_output_bytes: 1024 * 1024,
    parser_version: 1,
    compat: "VyOS dnsmasq/powerdns integration",
};

pub static LLDP_NEIGHBORS: Operation = Operation {
    name: "lldp_neighbors",
    kind: OpKind::Command {
        argv: &[
            "/usr/sbin/lldpcli",
            "-f",
            "json",
            "show",
            "neighbors",
            "details",
        ],
        privileged: false,
    },
    max_output_bytes: 4 * 1024 * 1024,
    parser_version: 1,
    compat: "lldpd 1.x",
};

pub static VYOS_VERSION_JSON: Operation = Operation {
    name: "vyos_version_json",
    kind: OpKind::File {
        path: "/usr/share/vyos/version.json",
    },
    max_output_bytes: 64 * 1024,
    parser_version: 1,
    compat: "VyOS shared version",
};

pub static CONFIG_BOOT: Operation = Operation {
    name: "config_boot",
    kind: OpKind::File {
        path: "/config/config.boot",
    },
    max_output_bytes: 8 * 1024 * 1024,
    parser_version: 1,
    compat: "VyOS configuration file",
};

pub static PROC_MEMINFO: Operation = Operation {
    name: "proc_meminfo",
    kind: OpKind::File {
        path: "/proc/meminfo",
    },
    max_output_bytes: 64 * 1024,
    parser_version: 1,
    compat: "Linux procfs",
};

pub static PROC_LOADAVG: Operation = Operation {
    name: "proc_loadavg",
    kind: OpKind::File {
        path: "/proc/loadavg",
    },
    max_output_bytes: 256,
    parser_version: 1,
    compat: "Linux procfs",
};

pub static PROC_UPTIME: Operation = Operation {
    name: "proc_uptime",
    kind: OpKind::File {
        path: "/proc/uptime",
    },
    max_output_bytes: 256,
    parser_version: 1,
    compat: "Linux procfs",
};

pub static PROC_NET_SNMP: Operation = Operation {
    name: "proc_net_snmp",
    kind: OpKind::File {
        path: "/proc/net/snmp",
    },
    max_output_bytes: 256 * 1024,
    parser_version: 1,
    compat: "Linux procfs net",
};

pub static PROC_NET_SNMP6: Operation = Operation {
    name: "proc_net_snmp6",
    kind: OpKind::File {
        path: "/proc/net/snmp6",
    },
    max_output_bytes: 256 * 1024,
    parser_version: 1,
    compat: "Linux procfs net",
};

pub static PROC_NET_NETSTAT: Operation = Operation {
    name: "proc_net_netstat",
    kind: OpKind::File {
        path: "/proc/net/netstat",
    },
    max_output_bytes: 256 * 1024,
    parser_version: 1,
    compat: "Linux procfs net",
};

pub static PROC_SOFTNET: Operation = Operation {
    name: "proc_softnet",
    kind: OpKind::File {
        path: "/proc/net/softnet_stat",
    },
    max_output_bytes: 256 * 1024,
    parser_version: 1,
    compat: "Linux procfs net",
};

pub static STATVFS: Operation = Operation {
    name: "statvfs",
    kind: OpKind::Statvfs,
    max_output_bytes: 1024,
    parser_version: 1,
    compat: "POSIX filesystem statistics",
};
