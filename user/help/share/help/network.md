# Network

Networking is managed by `netd`, which configures wired Ethernet, maintains `/etc/resolv.conf`, synchronizes the clock via SNTP, and responds to `.local` mDNS lookups.

## Wired Ethernet

- Connect an Ethernet cable to the Raspberry Pi 4 Gigabit Ethernet port (`eth0`).
- By default, `netd` requests an IPv4 address, gateway, and DNS servers automatically using DHCPv4.
- Once connected, the board advertises `<hostname>.local` over multicast DNS (default `ferrite.local`).

## Static IP Configuration

You can switch between DHCP and Static IPv4 in **Settings -> Network**, or edit `/etc/ferrite.conf` as an administrator and validate with:

```
sudo netd --check
sudo service netd restart
```

## Checking Connectivity

```
ip addr
ip route
cat /etc/resolv.conf
ping -c 4 192.168.1.1
host example.com
```

> Reminder: Wi-Fi and Bluetooth are not included in this version of Ferrite OS. Use wired Ethernet for all network access.
