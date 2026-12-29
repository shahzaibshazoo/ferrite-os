# Users & Sudo

Ferrite OS follows a strict least-privilege model. Everyday work runs under a standard user account, while administrative changes use `sudo`.

## Accounts & Groups

- Passwords are stored as salted **Argon2id** hashes and require at least 8 characters.
- Members of the `admin` group can run commands as root using `sudo`.
- Reserved names (`root`, `admin`, `video`) cannot be created as regular user accounts.

## Managing Users

Use **Settings -> Users** for a guided interface, or use the terminal commands:

```
sudo useradd -m jamie
sudo passwd jamie
sudo usermod -aG admin jamie
sudo userdel jamie
```

Change your own password at any time with:

```
passwd
```

## Using `sudo` Safely

Prefix administrative commands with `sudo` and enter your own account password when prompted:

```
sudo service netd status
sudo reboot
```

See [Commands: Users & Privilege](cmd-accounts.md) for the full list of account utilities.
