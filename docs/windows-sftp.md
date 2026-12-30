# SFTP on Windows

tfm opens SFTP servers through `ssh`, the OpenSSH client. Windows 10 and 11 can install it, and many PCs already have it.
Run the commands on this page in PowerShell.

## Check what you have

```powershell
ssh -V
```

- **8.4 or newer**, such as `OpenSSH_for_Windows_9.5p2`: you are ready. That one is tested with tfm.
- **Older than 8.4:** tfm can't ask you for passwords. [Update it](#update-it).
- **"ssh is not recognized":** [install it](#install-it).

## Install it

1. Open Start, type `Optional features` and open it.
2. On Windows 11, select **View features**. On Windows 10, select **Add a feature**.
3. Find **OpenSSH Client** and add it.

Or in PowerShell as an administrator:

```powershell
Add-WindowsCapability -Online -Name OpenSSH.Client~~~~0.0.1.0
```

Then open a new terminal window, so that it finds `ssh`. You don't need OpenSSH Server.

## Update it

The included client is part of Windows, so install the updates of Windows first. If it is still too old, get a newer one
from [Microsoft's OpenSSH releases](https://github.com/PowerShell/Win32-OpenSSH/releases):

1. Download the `.msi` file, for most PCs the one with `Win64` in its name.
2. In its folder, as an administrator: `msiexec /i <name of the file>.msi ADDLOCAL=Client`
3. It goes to `C:\Program Files\OpenSSH`. In the system's `Path` variable, put that folder above
   `%SYSTEMROOT%\System32\OpenSSH\`, because the first one found is used.
4. Open a new terminal window and check with `ssh -V`.

## Your servers

In tfm, press F2 and then `0` for the list of servers, and `+` to add one. Servers in ssh's own configuration are in the
list too. That is the file `%USERPROFILE%\.ssh\config`, without an extension:

```
Host web
    HostName web.example.com
    User deploy
    IdentityFile ~/.ssh/id_ed25519
```

## Keys

Create a key, and give it a passphrase when asked:

```powershell
ssh-keygen -t ed25519
```

Add the content of `%USERPROFILE%\.ssh\id_ed25519.pub` to the file `~/.ssh/authorized_keys` on the server. Never share the
file without `.pub`.

tfm asks for the passphrase, and can save it in Windows Credential Manager. Or let an agent keep the key:

- **The agent of Windows** is off at first. Turn it on in PowerShell as an administrator, then add the key:

  ```powershell
  Get-Service ssh-agent | Set-Service -StartupType Automatic
  Start-Service ssh-agent
  ssh-add $env:USERPROFILE\.ssh\id_ed25519
  ```

- **1Password:** turn on **Use the SSH Agent** in Settings > Developer. The service "OpenSSH Authentication Agent" must
  be stopped and disabled in `services.msc`, because only one of them can run.

## When it doesn't work

First try `ssh name` in a terminal. If that fails too, the problem is in ssh or on the server, not in tfm.

| Message | What to do |
|---------|------------|
| tfm needs the OpenSSH client | [Install it](#install-it), then open a new terminal window. |
| Permission denied, without a question | Check that `ssh -V` shows 8.4 or newer. If it does, the server doesn't accept your key or user name. |
| Bad owner or permissions | Others may change the file `config`. Use the command below. |
| Unprotected private key file | Others may read the key. Use the command below with the name of the key. |
| The server's key has changed | Ask whoever runs the server. Only if the change is expected, run the command that tfm shows. |
| Could not resolve hostname | Check the name for typing errors, and whether you need a VPN. |
| Connection timed out, connection refused | Check the port, and that the server is on and accepts SSH. |

This lets only you and the system use the file:

```powershell
icacls $env:USERPROFILE\.ssh\config /inheritance:r /grant:r "${env:USERNAME}:F" "SYSTEM:F"
```
