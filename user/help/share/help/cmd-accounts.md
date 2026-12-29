# Commands: Users & Privilege

Account management, authentication, and privilege elevation commands provided by `accounts`.

## Session & Identity

| Command | Summary |
| --- | --- |
| `whoami` | Print the effective username |
| `id` | Print user ID (UID), group ID (GID), and group memberships |
| `groups` | List groups that a user belongs to |
| `login` | Start an authenticated terminal login session |
| `passwd` | Change your own password (or another user's password with `sudo`) |
| `checkpass` | Internal password verification helper used by login and lock screens |

## Privilege Elevation & Administration

| Command | Summary |
| --- | --- |
| `sudo` | Run a single command as root (requires membership in `admin` group) |
| `su` | Switch user identity in the current terminal |
| `useradd` | Create a new user account and home directory (requires `sudo`) |
| `usermod` | Modify a user's groups, shell, or home directory (requires `sudo`) |
| `userdel` | Remove a user account (requires `sudo`) |

Example creating an administrator account:

```
sudo useradd -m sam
sudo passwd sam
sudo usermod -aG admin sam
```
