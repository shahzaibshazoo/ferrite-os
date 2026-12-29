# Remote Desktop

You can view and control the Ferrite OS graphical desktop remotely using any standard VNC (RFB 3.3 / 3.7 / 3.8) viewer.

## Security by Default

The remote desktop daemon `remoted` listens **only on loopback** (`127.0.0.1:5900`). It refuses to bind to public network interfaces so unencrypted RFB traffic never crosses the network. Every connection is tunneled through SSH and checked against the session owner or `root`.

## Connecting with a VNC Viewer

Option 1: Use a viewer with built-in SSH tunneling (such as TigerVNC):

```
vncviewer -via alex@ferrite.local localhost:0
```

Option 2: Open an SSH port forward first, then connect any VNC client to `127.0.0.1:5900`:

```
ssh -N -L 5900:127.0.0.1:5900 alex@ferrite.local
```

Then open `127.0.0.1:5900` in your VNC viewer.

## Managing `remoted`

- Enable or disable Remote Desktop in **Settings -> Remote Access**, or via `sudo service remoted start` / `stop`.
- Configuration lives in `/etc/remoted.conf`.
- Up to four simultaneous RFB viewers are supported.
