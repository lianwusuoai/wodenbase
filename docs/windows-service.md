# Windows service

Run wodenbase as a native Windows service with a dedicated virtual account,
private configuration and a separate data directory. The installer is
included in [Windows x64 packages](release-notes-1.1.5.md#downloads) starting
with version 1.1.2. Keep the script and server from the same build.

For a source build, use [scripts/install-windows-service.ps1](../scripts/install-windows-service.ps1)
with `-Binary` pointing to the built server.

## Install

Verify the archive, extract it to a local NTFS volume and open an elevated
64-bit Windows PowerShell 5.1 prompt in the extracted directory.

```powershell
.\install-windows-service.ps1
Get-Service wodenbase
```

Installation leaves the service stopped with manual startup. Review the
configuration before starting it. Default locations on a standard installation
are shown below. The installer uses the Windows Program Files and ProgramData
known folders.

| Item | Default |
| --- | --- |
| Service and virtual account | `wodenbase` and `NT SERVICE\wodenbase` |
| Server copy | `C:\Program Files\Wodenbase-wodenbase\wodenbase.exe` |
| Configuration | `C:\Program Files\Wodenbase-wodenbase\wodenbase.cnf` |
| Data | `C:\ProgramData\Wodenbase-wodenbase\data` |
| Error log | `system\logs\wodenbase.err` under the data directory |
| Listener | `127.0.0.1:8738` |
| Durability | `strict` |

Administrators and SYSTEM manage the installation. The virtual account has
read and execute access to the installation and Modify access to its database.
It also needs write access to the instance-specific parent of the data
directory to flush directory metadata during initialization.
Read the random initial `root_password` from the private configuration as an
administrator. It initializes new accounts only. The installer never migrates
the quick-start database or resets existing credentials.

```powershell
Start-Service wodenbase
.\wodenbase-cli.exe --no-config -h127.0.0.1 -P8738 -uroot -p -e 'SELECT 1' test
Set-Service -Name wodenbase -StartupType Automatic
Restart-Service wodenbase
Stop-Service wodenbase
```

For another instance, specify an unused service name and port. The two
activation switches are independent. This example enables boot startup and
starts the newly installed service immediately.

```powershell
.\install-windows-service.ps1 -Name analytics -Port 8740 -Automatic -Start
```

Use 1–64 ASCII letters, digits, hyphens or underscores, starting with a letter
or digit. Each instance has its own account and directories (replace the
last `wodenbase` in each directory name with the instance name). Use the
same spelling for all operations. Repeat installation with the same binary
and name preserves configuration, data and activation state unless activation
is requested. Use `-Port` only when creating a new configuration. Name,
installation or binary conflicts require manual review.

## Configuration and lifecycle

Use [startup configuration](configuration.md) for database settings. Supply
an absolute `data_dir`. Other relative paths resolve against the directory
containing the service configuration. Check machine-wide `WB_*` environment
variables, which take precedence over file settings. To adopt existing data,
stop the original server, verify format compatibility and grant the instance
account the required access before changing the configuration. Changes take
effect on restart.

SCM starts the installed executable with the internal `--windows-service`
entry point and an absolute configuration file. Service startup completes
after recovery, listener setup and TLS initialization. Verify access with SQL.
For failures check `sc.exe query wodenbase`, the Windows Application event log
under the service name (event 1, see the event data), and the database error log.
If activation fails, the registration is retained for repair and retry.

Windows stop, preshutdown and shutdown requests use normal connection drain,
rollback and checkpoint processing. The preshutdown budget is five minutes.
OS shutdown deadlines can interrupt long operations. The next start then
uses normal crash recovery. SCM retries an unexpected process exit once after
five seconds, with the failure count reset after a day without failures.
A controlled SQL `SHUTDOWN` leaves the service stopped. Use `Restart-Service`
for process replacement. SQL `RESTART` and `FORCE_RESYNC` operations requiring
self-restart return error 3707 before stopping the service. Foreground Windows
execution retains its normal restart behavior.

## Uninstall

```powershell
.\install-windows-service.ps1 -Uninstall
.\install-windows-service.ps1 -Name analytics -Uninstall
```

Uninstall verifies the installed instance, waits for it to stop, removes its
registration and server copy, and keeps the configuration, installer record
and data. Close outstanding service management handles if deletion is pending.
To reuse the preserved instance, reinstall the same binary using the same
name without `-Port`. This script does not perform upgrades or migrations.
