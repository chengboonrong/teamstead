# Mac host with Colima

Use this to run the [single-host deployment](README.md) on an Apple Silicon Mac, such as a Mac mini.
The Compose stack runs unchanged inside a [Colima](https://github.com/abiosoft/colima) Linux VM
bridged onto the LAN. Port forwarding can hide the client's address behind a bridge
or router. [Check the address recorded in audit](#deploy-and-verify) before relying
on per-client rate limits.

## Prepare the Mac

- Use wired Ethernet on `en0`. Turn on FileVault, install macOS updates and keep the Mac awake
  with `sudo pmset -a sleep 0 disksleep 0 autorestart 1`.
- After a power loss, FileVault waits at the unlock screen. Teamstead stays down until someone
  unlocks the Mac with the dedicated admin account. Use a UPS.
- Use a dedicated admin account with SSH key login only. Keep a clean checkout of the reviewed
  revision at `~/teamstead`. Keep the [provisioned](README.md#provision) TLS directory and
  Directory key in `~/.teamstead`, created with `mkdir -m 700`.
- Install the tools with [Homebrew](https://brew.sh):
  `brew install colima docker docker-compose gnupg python jq`. To let Docker find Compose, add
  `"cliPluginsExtraDirs": ["/opt/homebrew/lib/docker/cli-plugins"]` to `~/.docker/config.json`.

## Start the VM

```sh
colima start --cpus 2 --memory 2 --disk 20 \
    --network-address --network-mode bridged --network-interface en0 \
    --port-forwarder none --mount ~/.teamstead --mount ~/teamstead/deploy
colima stop
brew services start colima
```

The first bridged start asks once for the account password. It installs `socket_vmnet` under
`/opt/colima` and adds `/etc/sudoers.d/colima`, so later starts need no password. From then on,
`brew services` starts the VM at every login of this account, with the saved settings.

Mount both folders. Mounts are read-only by default. Compose bind-mounts `init.sql` and the nginx
files from `deploy/`, and the inputs from `~/.teamstead`. A path that is not mounted becomes an
empty directory inside the VM, and `migrate` then fails with `production migration: grant failed`.
`--port-forwarder none` keeps port 443 on the VM's own address, off the Mac's interfaces.

Read the VM's address with `colima ls -j | jq -r .address`. Reserve it in DHCP.
Keep public forwarding disabled until the LAN checks pass. Inspect the Mac's listeners
with `lsof -nP -iTCP -sTCP:LISTEN | grep -E 'limactl|colima'`. Investigate any
unexpected forwarding or port conflicts before continuing.

## Load the image

Build and check the image on the build host for `linux/arm64`, as in
[Build and rehearse](README.md#build-and-rehearse). Set `MAC_HOST` to the Mac’s SSH hostname and
`MAC_ACCOUNT` to its dedicated admin account. Copy the image and compare config digests.
Docker 29's containerd image store reports a different image ID for the same image.

```sh
docker save "$TEAMSTEAD_IMAGE" | ssh "$MAC_ACCOUNT@$MAC_HOST" /opt/homebrew/bin/docker load
config() { docker save "$TEAMSTEAD_IMAGE" | tar -xOf - manifest.json | jq -r '.[0].Config'; }
```

Run `config` on both hosts and require the same `blobs/sha256/…` value.

## Deploy and verify

On the Mac, follow [Provision](README.md#provision), the [deployment shell](README.md#deployment-shell) and
[First admin](OPERATIONS.md#first-admin). Generate the three database and token secrets on the
Mac. Then run `deploy/readiness.sh` from a client on the LAN that resolves `PUBLIC_HOST` to the
VM's address. Check that the audit log records the client's own address. The request with the
spoofed header must get 401:

```sh
curl -sS -X POST -o /dev/null -w '%{http_code}\n' -H "Origin: https://$PUBLIC_HOST" \
    -H 'X-Forwarded-For: 203.0.113.9' "https://$PUBLIC_HOST/mcp/employee"
```

On the Mac, read the address that audit recorded:

```sh
teamstead_compose exec -T postgres psql -XAt -U hr_admin -d teamstead -c "SELECT host(client_ip)
    FROM audit_log WHERE action_name = 'auth_gate' ORDER BY timestamp_utc DESC LIMIT 1"
```

Compare the result with the test client's LAN address. Stop if you see the spoofed
address, a bridge address or any other mismatch. Then forward only TCP 443 to the
VM for an external test client. Repeat the check from outside the LAN and verify
that audit shows that client's public address. Keep wider access closed until it passes.

## Restarts and backups

1. During a synthetic rehearsal, restart the Mac and unlock FileVault. Check the Docker
   context with `docker context show` and the reserved VM address with `colima ls -j`.
   Reload the [deployment shell](README.md#deployment-shell) and check
   `teamstead_compose ps -a`. Repeat the readiness and client IP checks.
   Record how long the service takes to recover.
2. Include synthetic payslips and leave documents. Take a [paired backup](RECOVERY.md)
   from the Mac using the deployment shell. Time the interruption and run a restore
   drill on an isolated host. Compare the restored records and files with the source
   and check the results against your recovery targets.

These checks do not exercise Google sign-in, email delivery or Directory sync.
Test those separately with synthetic accounts before using employee data.
