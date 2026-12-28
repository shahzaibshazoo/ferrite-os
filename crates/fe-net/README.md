# fe-net

The TCP/IP stack of the Ferrite kernel, built on smoltcp. It offers TCP, UDP
and ping sockets with the numbers of `fe_abi::net`, a loopback interface, DHCP,
a link local address when no server answers, and fixed addresses. `no_std` with
`alloc`, IPv4 only.

## Usage

```rust,ignore
let stack: Arc<NetStack<SpinLock>> = Arc::new(NetStack::new(
    card,                 // Arc<dyn fe_hal::NetDevice>
    Config::default(),
    Box::new(random_u64), // FnMut() -> u64 + Send
    events,               // Arc<dyn NetEvents>
));

// Interrupt handler of the card.
if stack.interrupt() {
    wake_network_thread();
}

// Network thread. `NetEvents::wake` must also wake it.
loop {
    let next = stack.poll(now_us());
    sleep_until_woken_or(next);
}

// A blocking system call: register as a waiter first, then try.
loop {
    let waiter = wait_queue.register(socket);
    match stack.recv(socket, &mut buffer) {
        Err(Errno::EAGAIN) => waiter.sleep(), // woken by NetEvents::ready
        other => break other,
    }
}
```

Rules for the kernel:

* No socket function blocks. `connect` gives `EINPROGRESS`; wait for `POLLOUT`
  and read `SO_ERROR`, or call `connect_status`.
* `SO_RCVTIMEO` is stored here and enforced by the kernel.
* Permission checks (`NETIF_CONFIG`, `SETHOSTNAME`) are the kernel's job.
* `poll` calls `NetDevice::poll`. Do not call it from anywhere else.
* `poll` returning a time that is not after `now` means more work is waiting.
* The functions take the stack lock and must not be called from interrupts,
  except `interrupt`.

## Behaviour worth knowing

* All of 127.0.0.0/8 is 127.0.0.1. Traffic to it and to the address of the card
  stays inside the machine.
* `listen` keeps up to `backlog` finished connections. Further attempts are
  ignored, so the other side tries again.
* Closing a stream with unread input resets the connection. Otherwise queued
  data is delivered in the background.
* A connection with unsent data whose peer is silent for two minutes ends with
  `ETIMEDOUT`.

## Limits

* A TCP connection holds 128 KiB receive and 64 or 128 KiB send buffer, so the
  default budget of 64 MiB (`Config::max_memory`) allows about 300
  connections. Beyond that `connect` gives `ENOBUFS` and incoming attempts are
  ignored.
* Datagrams can be sent with up to 4068 bytes and received with up to 65507.
  Echo requests larger than 4068 bytes are not answered.
* A UDP port shared with `SO_REUSEADDR` delivers each datagram to one socket
  only.
* Initial sequence numbers come from smoltcp's small generator, seeded once
  from the random source. It is not a cryptographic generator. There are no SYN
  cookies.
* smoltcp asks for at most one unknown hardware address a second, so the first
  contacts with several new neighbours at once are spread over a few seconds.
* Addresses from DHCP or configuration are not tested for conflicts. Only link
  local addresses are.
* Congestion control is Reno. There is no IPv6.

## Tests

`cargo test -p fe-net` runs stacks joined by a simulated wire with delay, loss,
duplication and reordering on a virtual clock. Add `-- --nocapture throughput`
to see memory to memory transfer rates, and `--release` to include the test
that the stack is usable from a thread with a small stack.
