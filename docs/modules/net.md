# fe-net, TCP/IP on top of smoltcp

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-net`

## Task

The network stack of the kernel. no_std with alloc, NetStack<L: RawMutex> around smoltcp 0.14 (enable the features you need: medium-ethernet, proto-ipv4, proto-igmp or its current name, socket-tcp, socket-udp, socket-icmp, socket-dhcpv4, alloc and so on). It takes an Arc<dyn fe_hal::NetDevice> and also provides the loopback interface.
- Socket table with non-blocking operations that map to the abi: create, bind, listen with a real backlog (several embryonic connections at the same time, no lost connection attempts between two accepts), accept, connect with progress reporting, send, receive, sendto and recvfrom for UDP with broadcast and multicast membership, ping sockets, shutdown in each direction, close with proper lingering in the background, options from fe_abi::net, readiness as POLL bits, socket errors. Everything that cannot finish returns EAGAIN and the kernel does the waiting. An event callback given at creation is invoked, outside of the lock, when the readiness of a socket may have changed.
- poll(now) runs the stack and returns when it wants to run again. A receive interrupt only sets a flag, all work is done in the network thread. Budget per call so that a flood of packets cannot starve the system.
- Traffic to the machine's own address and to 127.0.0.0/8 goes through the loopback interface, including connections between sockets of the same machine.
- Automatic configuration: DHCP with renewal, and when there is no answer within 8 seconds after the link came up, a 169.254 address chosen from the MAC address with conflict probing (RFC 3927) while DHCP goes on in the background. When the link goes down and comes back, start again. Fixed addresses from NetConfig. DHCP answers are untrusted. The hostname is sent to the DHCP server.
- Randomised initial sequence numbers, ephemeral ports 49152 to 65535 from the given random source, no half open connection exhaustion: limit and recycle the oldest.
- Buffers: at least 64 KiB per direction for TCP with window scaling, bounded total memory, throughput in mind (a gigabit link should reach several hundred megabits per second on the Pi, so avoid needless copies and allocations per packet).
- Answers echo requests, sends port unreachable, interface statistics, NetIf and SocketInfo lists.
Tests on the laptop with two or three stacks joined by a simulated wire with delay, loss, duplication and reordering: large transfers with checksum, many connections at once, close in all orders, connection refused, listen backlog overflow, DHCP against a small server in the test, link local fallback, loopback, multicast, ping, random garbage frames never panic. Print the throughput of a memory to memory transfer.

## Notes for users of this module

`NetStack<L: RawMutex>` (Send+Sync):
- `new(Arc<dyn NetDevice>, Config, RandomSource, Arc<dyn NetEvents>)`, `loopback_only(Config, RandomSource, events)` when there is no card
- `RandomSource = Box<dyn FnMut() -> u64 + Send>`; feed it from the hardware RNG
- `interrupt() -> bool`, `poll(now_us) -> u64` (next wake time. <= now means run again)
- `socket(kind) -> SocketId`, `set_owner(id, pid)`, `bind`, `listen(id, backlog)`, `accept -> (SocketId, SockAddr)`, `connect`, `connect_status`
- `send`, `send_to(id, data, Option<&SockAddr>)`, `recv`, `recv_from -> (usize, SockAddr)`
- `shutdown`, `close`, `set_option/option(id, SO_*, usize)`, `readiness -> u16`, `local_address`, `peer_address`
- `interfaces()`, `configure(&NetConfig)`, `set_hostname(&str)`, `socket_list()`, `memory_used()`
- `SocketId::raw()/from_raw(u32)`

`NetEvents`: `ready(SocketId)`, `wake()`, `log(Level, fmt::Arguments)`. All are called without the lock.

Pitfalls:
- `wake()` must wake the network thread, or queued output waits up to 500 ms.
- Register the waiter before trying an operation. `ready` may name an already closed socket.
- `connect` returns EINPROGRESS: wait POLLOUT, then read SO_ERROR.
- `poll` calls `NetDevice::poll`; nothing else should.
- Only `interrupt` is safe from interrupt context (no lock).
- Before the first poll the link counts as down (ENETDOWN).
- Call `set_owner` after `accept`.
- Permission checks and SO_RCVTIMEO are the kernel's job.
- Ping: send a whole ICMP echo request. The identifier is overwritten and equals the local port.
- UDP `connect` with family 0 removes the default destination.
- `Config::max_memory` (64 MiB default) comes from the kernel heap, about 300 TCP connections.
- Max datagram sent: `MAX_DATAGRAM` = 4068.

## Known gaps

* Not run on a Pi or against another TCP/IP implementation or a real DHCP server. All peers were this stack and a small test DHCP server.
* Throughput on the Pi with GENET is unmeasured. Each frame is copied once in each direction and there is no checksum offload.
* The generic NetStack is only instantiated by laptop tests. The bare metal build compiles the crate but does not exercise it there.
* Stack depth was checked on x86_64 release only: a 24 KiB thread runs construction and traffic. It was not measured on aarch64, and a dev-profile build needs more than 32 KiB.
* Initial sequence numbers come from smoltcp's non-cryptographic generator, seeded once. No SYN cookies. Half open connections are limited and recycled.
* smoltcp sends at most one ARP request per second for all neighbours, so first contacts with several new hosts are delayed. Own addresses are preloaded to avoid this.
* No conflict detection or DHCPDECLINE for DHCP and fixed addresses. smoltcp answers ordinary ARP requests by unicast, also for link-local addresses (RFC 3927 prefers broadcast).
* UDP and ping payloads above 4068 bytes cannot be sent, and larger echo requests are not answered. Reception up to 65507 is tested.
* A UDP port shared via SO_REUSEADDR delivers to one socket only. ICMP host or network unreachable is not reported to TCP sockets.
* About 256 KiB of buffers per TCP connection (192 KiB under pressure), so roughly 300 connections with the default budget.
* Reno congestion control and smoltcp's 1 s minimum retransmission timeout limit throughput on lossy links. No IPv6, urgent data, SO_LINGER, buffer size options or peek.
* DHCP offers unicast to the new address are not covered by a test. Reading smoltcp shows they are processed before the destination address check.

## Remarks on the contract

* smoltcp 0.14 (dependency): the unscaled window in SYN and SYN-ACK is later read as scaled, so with a receive buffer that is not 2^k - 1 a peer can send past the buffer and hit an assert (remote panic). fe-net uses 131071 byte receive buffers. Any other user of smoltcp TCP must do the same.
* smoltcp 0.14 does not answer ARP probes with sender address 0.0.0.0 (RFC 5227). fe-net answers them itself.
* Kernel: nothing uses fe-net yet. It needs a network thread, the NetEvents implementation, a lock type implementing RawMutex, and a heap able to give up to Config::max_memory (64 MiB by default, lower it if the kernel heap is smaller).
* fe-hal NetDevice has no multicast filter or checksum offload interface. Multicast works today only because fe-genet runs promiscuous.
