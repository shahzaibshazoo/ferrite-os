# Commands: Network & Transfer

Network diagnostics, interface configuration, and HTTP transfer utilities from `sysutils`.

## Interfaces, Routing, and Diagnostics

| Command | Summary |
| --- | --- |
| `ip` | Show or configure addresses, links, and routes (`ip addr`, `ip route`) |
| `ifconfig` | Classic view of network interface addresses and byte counters |
| `ping` | Send ICMP echo requests to test reachability and latency |
| `host` / `nslookup` | Query DNS records using `/etc/resolv.conf` |
| `ss` / `netstat` | List listening TCP/UDP ports and active sockets |
| `netspeed` | Measure network throughput across interfaces |
| `wol` | Send a Wake-on-LAN magic packet to a MAC address |

## Data Transfer & Simple Servers

| Command | Summary |
| --- | --- |
| `curl` | Transfer data over plain HTTP (`http://...`) |
| `wget` / `fetch` | Download files over plain HTTP (`http://...`) |
| `nc` | Raw TCP/UDP client and listener for debugging sockets |
| `httpd` | Serve a local directory over plain HTTP |

> Note: `curl`, `wget`, and `fetch` support plain HTTP only in this version. For encrypted transfers across a network, use `sftp` or `scp` over SSH.

Example network check:

```
ip addr
ss -tln
ping -c 4 192.168.1.1
```
