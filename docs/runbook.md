# Runbook

How to set up, deploy, back up, restore and watch the API on its one Azure VM. The files it installs are in `deploy/`. Settled by the session on 22 December 2026 (LUM-72), so the owner can overturn it. A statement marked "assessment" is a judgement, not a sourced fact.

Every value in this file is a placeholder: `example.com` hosts, `<angle brackets>` for what the owner supplies. No secret is in the repository.

## The VM

One VM, Ubuntu Server 26.04 LTS x86_64, chosen by the owner on 22 December 2026. The binary needs glibc 2.39 or newer and 26.04 has 2.43 (read on the VM on 22 December 2026). CI builds for x86_64 only and on `ubuntu-24.04` runners, because a binary linked against glibc 2.39 runs on 2.43 and the other way round it would not (assessment). The VM runs PostgreSQL 18, Caddy, the API, pgBackRest and fail2ban, with no Docker and no swap.

It has two disks. The system disk is a Premium SSD of 32 GiB. The data disk `lumio_db` is a Premium SSD v2 of 32 GiB, formatted ext4 and mounted at `/var/lib/postgresql`, so the cluster and its WAL are on it. The PostgreSQL configuration and log stay on the system disk.

| What | Where |
|---|---|
| Releases | `/opt/lumio/releases/lumio-X.Y.Z/`, with `/opt/lumio/current` and `/opt/lumio/previous` as symlinks |
| Scripts | `/opt/lumio/deploy`, a symlink to `/opt/lumio/current/deploy`, so the scripts always match the running release |
| Site values | `/etc/lumio/`, root only |
| Units | `/etc/systemd/system/` |
| Database | `/var/lib/postgresql/18/main` on the data disk, configuration in `/etc/postgresql/18/main/` on the system disk |
| Data disk | `/dev/disk/azure/data/by-lun/0` (LUN 0), label `lumio_db`, mounted by UUID from `/etc/fstab` with `defaults,nofail` |
| Backups | Azure Blob container `backups`. WAL waits in `pg_wal` until pgBackRest has archived it, and its async spool in `/var/spool/pgbackrest` holds only acknowledgements |

### Files and modes

| File | Owner and mode | Holds |
|---|---|---|
| `/etc/lumio/api.env` | root, 0600 | Every site value of the API, secrets included (next table). Read by systemd as root. |
| `/etc/lumio/owner.env` | root, 0600 | `LUMIO_OWNER_DATABASE_URL`. Read only by `deploy`, for `lumio-migrate`. |
| `/etc/lumio/operator.env` | root, 0600 | `LUMIO_OPERATOR_DATABASE_URL`, and `LUMIO_CONSOLE_ORIGIN`, the origin of the console of Lumio staff. Read only by `lumio-admin`. |
| `/etc/lumio/caddy.env` | root, 0600 | `LUMIO_API_HOST`, the host name of the API. |
| `/etc/caddy/origin.pem` | root, 0644 | The Cloudflare Origin CA certificate of every site (first-time step 12). Public. |
| `/etc/caddy/origin.key` | root:caddy, 0640 | Its private key. Only root and Caddy read it. |
| `/etc/caddy/origin-pull-ca.pem` | root, 0644 | The public certificate of the CA that signed the origin pull client certificate. Caddy accepts client certificates of this CA only. Public. |
| `/etc/caddy/sites/` | root, 0755 | One file `<name>.caddy` (root, 0644) for each other site of this VM, from the repository of that site. A mistake in one stops the next start of Caddy, and the API with it, so run the `caddy validate` of "Alerts" before the reload. |
| `/etc/lumio/heartbeats.env` | root, 0600 | `LUMIO_HEARTBEAT_BACKUP` and `LUMIO_HEARTBEAT_JOURNAL`, the two heartbeat URLs. Each holds a token. |
| `/etc/lumio/fcm-service-account.json` | root, 0600 | The Firebase service-account key. |
| `/etc/pgbackrest/conf.d/site.conf` | root:postgres, 0640 | The storage account and the cipher pass. PostgreSQL runs `archive_command` with its own environment, so pgBackRest reads these from a file and not from `PGBACKREST_*` variables. |
| `/etc/fail2ban/jail.d/lumio.local` | root, 0644 | The ban rules for SSH, copied from `deploy/fail2ban/lumio.local`. |
| `/etc/fail2ban/jail.d/site.local` | root, 0644 | `ignoreip`, the admin address that is never banned. Site value, not in the repository. |

Database passwords are 64 hex characters from `openssl rand -hex 32`, so no file needs quoting or URL escaping.

`api.env` holds one `NAME=value` per line, with no quotes:

| Variable | Value |
|---|---|
| `LUMIO_DATABASE_URL` | `postgres://lumio_app:<hex>@127.0.0.1:5432/lumio` (secret) |
| `LUMIO_WEB_ORIGIN` | `https://app.example.com` |
| `LUMIO_RESEND_API_KEY` | the Resend key (secret) |
| `LUMIO_MAIL_FROM` | `Lumio <no-reply@example.com>` |
| `LUMIO_TURNSTILE_SECRET_KEY` | the secret key of the Turnstile widget (secret). Unset until `lumio-web` shows the widget ("Turnstile") |
| `LUMIO_PHOTO_CONTAINER_URL` | `https://<account>.blob.core.windows.net/photos` |
| `LUMIO_PHOTO_CONTAINER_SAS` | the container SAS of `photos`, without the leading `?` (secret) |
| `LUMIO_PLAN_MONTHLY_PER_OUTLET`, `LUMIO_PLAN_YEARLY_PER_OUTLET` | whole rupiah |
| `LUMIO_BANK_NAME`, `LUMIO_BANK_ACCOUNT_NUMBER`, `LUMIO_BANK_ACCOUNT_HOLDER` | the owner's bank account, never in the repository |
| `LUMIO_MIN_VERSION_CASHIER_ANDROID`, `LUMIO_MIN_VERSION_CASHIER_DESKTOP` | unset at launch |
| `LUMIO_CONSOLE_ORIGIN` | `https://console.example.com` |
| `LUMIO_OPERATOR_DATABASE_URL` | `postgres://lumio_operator:<hex>@localhost/lumio?host=/var/run/postgresql`, as in `operator.env` (secret) |
| `LUMIO_CONSOLE_KEY` | the output of `openssl rand -hex 32` (secret) |

Set the last three, the settings of the console of Lumio staff, together: all three or none. Without them the console is off, and its routes answer 404. A mistake in one of them switches off the console and not the API: startup logs an `ERROR` line that names the setting ("Alerts").

The unit sets `LUMIO_ENV=production`, `LUMIO_BIND_ADDR=127.0.0.1:8080` and `RUST_LOG=info` itself. `LUMIO_PIN_ITERATIONS` and `TOKIO_WORKER_THREADS` stay unset. `LUMIO_FCM_SERVICE_ACCOUNT_FILE` comes from the drop-in `fcm.conf`, which points into the credentials directory of the unit, so the key is readable by the API alone. The README, "Run", describes every variable.

### Turnstile

`startRegistration` checks a Cloudflare Turnstile token when `LUMIO_TURNSTILE_SECRET_KEY` is set (LUM-285). Turn it on in this order, because a server with the key refuses a sign-up page that sends no token:

1. Release the API with this setting unset. It accepts `turnstileToken` and ignores it.
2. In the Cloudflare dashboard open Turnstile and add a widget for the host name of the web back office (`LUMIO_WEB_ORIGIN` without `https://`). It gives a site key and a secret key.
3. Release `lumio-web` with the widget and the site key.
4. Add `LUMIO_TURNSTILE_SECRET_KEY=<secret key>` to `/etc/lumio/api.env`, run `systemctl restart lumio-api`, and do a real sign-up.

To turn it off, remove the line and restart. While Cloudflare cannot be asked, or refuses the key, sign-ups go on unchecked and every one logs `Turnstile could not check a sign-up`, which raises the journal alert.

## First-time setup

Steps 1, 2 and 16 run on your own machine with the Azure CLI, after `az login`. Do the others on the new VM in one root shell (`ssh <admin user>@<public IP address>`, then `sudo -i`), because later steps use the variable `D` that step 6 sets. A step marked "owner" needs an input the session does not have (see "Launch checklist").

1. **Region and size.** The size is `Standard_B2als_v2` (2 vCPU, 4 GiB, x86-64, no temporary disk).
   ```
   az vm list-skus --location indonesiacentral --size Standard_B2als_v2 --output table
   az vm list-usage --location indonesiacentral --output table
   ```
   The first command must list the size. Its Zones column names every zone that sells it, and its Restrictions column names the zones that refuse it for this subscription (`type: Zone`). Use a zone that Restrictions does not name. For the owner's subscription it names zones 2 and 3 (run on 22 December 2026), so the VM is in zone 1. Only a restriction of `type: Location` means the region refuses the size. The second must leave 2 vCPUs free in the total and in the Basv2 family. Ask Azure for more quota if it does not. If the region does not sell the size or refuses it, run the same with `southeastasia`, check that Premium SSD v2 is offered there (<https://learn.microsoft.com/en-us/azure/virtual-machines/disks-deploy-premium-v2>, "Regional availability", checked 22 December 2026), and record the fallback in `docs/stack.md`, layer 15, in the same pull request (data then leaves Indonesia, `research/data-protection.md`). A VM that already runs keeps its region.
2. **Azure resources (owner).** The owner made these in the Azure portal on 22 December 2026, so the commands below have not been run. They follow the Azure CLI reference (<https://learn.microsoft.com/en-us/cli/azure/vm>, <https://learn.microsoft.com/en-us/cli/azure/disk> and <https://learn.microsoft.com/en-us/cli/azure/vm/disk>, checked 22 December 2026) and are the way to rebuild the same VM.
   - The VM `lumio` in zone 1: Ubuntu Server 26.04 LTS (Gen2, Trusted Launch), a system disk of Premium SSD 32 GiB (the image is 30 GB, so 32 GiB is the smallest size that fits), a system-assigned identity and accelerated networking. `<admin user>` is its sign-in name.
   - The data disk `lumio_db`: Premium SSD v2, 32 GiB, 3,000 IOPS and 125 MB/s, a 4096-byte sector size, in the same zone, at LUN 0. It is not deleted with the VM.
   ```
   az group create --name lumio --location indonesiacentral
   az vm create --resource-group lumio --name lumio --zone 1 \
     --image Canonical:ubuntu-26_04-lts:server:latest --size Standard_B2als_v2 \
     --storage-sku Premium_LRS --os-disk-size-gb 32 \
     --security-type TrustedLaunch --enable-secure-boot true --enable-vtpm true --accelerated-networking true \
     --admin-username '<admin user>' --ssh-key-values ~/.ssh/id_ed25519.pub \
     --public-ip-sku Standard --public-ip-address-allocation static --assign-identity '[system]' \
     --nsg lumio-nsg --nsg-rule NONE
   az disk create --resource-group lumio --name lumio_db --location indonesiacentral --zone 1 \
     --sku PremiumV2_LRS --size-gb 32 --disk-iops-read-write 3000 --disk-mbps-read-write 125 \
     --logical-sector-size 4096
   az vm disk attach --resource-group lumio --vm-name lumio --name lumio_db --lun 0 --caching None
   ranges=$(curl -fsS https://www.cloudflare.com/ips-v4 | tr '\n' ' ')
   az network nsg rule create --resource-group lumio --nsg-name lumio-nsg --name HTTP --priority 100 \
     --access Allow --protocol Tcp --source-address-prefixes $ranges --destination-port-ranges 80
   az network nsg rule create --resource-group lumio --nsg-name lumio-nsg --name HTTPS --priority 101 \
     --access Allow --protocol Tcp --source-address-prefixes $ranges --destination-port-ranges 443
   az network nsg rule create --resource-group lumio --nsg-name lumio-nsg --name ssh --priority 110 \
     --access Allow --protocol Tcp --source-address-prefixes Internet --destination-port-ranges 22
   ```
   SSH is open to every address on purpose, and the owner chose that over one admin address. The VM takes keys only (`passwordauthentication no`, `permitrootlogin prohibit-password`), and fail2ban in step 7 bans an address after three failed sign-ins. 
   HTTP and HTTPS reach the VM only from Cloudflare (owner decision, 22 December 2026, LUM-104). `$ranges` is the 15 IPv4 ranges of <https://www.cloudflare.com/ips-v4>, unquoted so that each is its own value (the page and <https://api.cloudflare.com/client/v4/ips> agreed on 22 December 2026). The VM has no public IPv6 address, so the IPv6 list does not matter. Any other address gets no answer on 80 and 443. The rules `HTTP` and `HTTPS` of the real group already hold these ranges. Caddy listens on 443 only, so nothing answers on port 80 even from Cloudflare (assessment: that rule could be closed, and it stays because the owner chose both ports). When Cloudflare changes its list, change a rule with `az network nsg rule update --resource-group lumio --nsg-name lumio-nsg --name HTTP --source-address-prefixes $ranges` and the same for `HTTPS` (<https://learn.microsoft.com/en-us/cli/azure/network/nsg/rule>, checked 22 December 2026, not run). `check-cloudflare` tells you when ("Alerts").

   Why two disks (assessment, prices from <https://prices.azure.com/api/retail/prices> filtered on `indonesiacentral`, checked 22 December 2026). A P4 (32 GiB) gives 120 IOPS and bursts to 3,500 for 30 minutes, and costs $5.28 a month (<https://learn.microsoft.com/en-us/azure/virtual-machines/disks-types>, checked 22 December 2026). Premium SSD v2 includes 3,000 IOPS and 125 MB/s in the price and bills $0.000119 a GiB an hour, which is about $2.78 a month for 32 GiB. Both disks together cost $8.06 a month, against $10.21 for one 64 GiB P6 that gives 240 IOPS. v2 cannot be an OS disk (<https://learn.microsoft.com/en-us/azure/virtual-machines/disks-deploy-premium-v2>, checked 22 December 2026), so the system keeps a P4. In this region a v2 disk belongs on a VM with a zone: on a VM without one Azure may copy the disk in the background for up to 24 hours, and a VM that was stopped may fail to start meanwhile (same page). A disk can grow later and can never shrink: see "Growing the data disk".

   The DNS record of the API is made in Cloudflare (step 12), pointing at the public IP address that `az vm create` prints.

   Then the storage account, with public read on `photos` only, and the role that lets the VM write its backups. `<account>` is a name of 3 to 24 lowercase letters and digits that nobody else on Azure uses.
   ```
   az storage account create --resource-group lumio --name <account> --location indonesiacentral \
     --kind StorageV2 --sku Standard_ZRS --min-tls-version TLS1_2 --allow-blob-public-access true
   az storage container-rm create --resource-group lumio --storage-account <account> --name backups --public-access off
   az storage container-rm create --resource-group lumio --storage-account <account> --name photos --public-access blob
   az role assignment create --role 'Storage Blob Data Contributor' --assignee-principal-type ServicePrincipal \
     --assignee-object-id "$(az vm show --resource-group lumio --name lumio --query identity.principalId --output tsv)" \
     --scope "$(az storage account show --resource-group lumio --name <account> --query id --output tsv)/blobServices/default/containers/backups"
   ```
   Make the SAS of the `photos` container as in "Rotating secrets", for step 11.
3. **Data disk.** Before any package, because the PostgreSQL package puts its cluster in `/var/lib/postgresql`. The disk is mounted there first, so the cluster lands on it. Debian's `postgresql@.service` has `RequiresMountsFor=/var/lib/postgresql/18/main` (<https://salsa.debian.org/postgresql/postgresql-common>, `systemd/system/postgresql@.service`, checked 22 December 2026), so PostgreSQL does not start on an empty folder when the disk is missing. `nofail` lets the VM boot and SSH work even then.
   ```
   disk=/dev/disk/azure/data/by-lun/0
   test -b "$disk" && echo "disk found"
   wipefs --noheadings "$disk"
   ```
   The block must print `disk found` and nothing else. Without that line there is no disk at LUN 0, so attach it first. Any other line means the disk holds data, so stop and find out whose. On an empty disk:
   ```
   mkfs.ext4 -L lumio_db "$disk"
   mkdir -p /var/lib/postgresql
   echo "UUID=$(blkid -s UUID -o value "$disk") /var/lib/postgresql ext4 defaults,nofail 0 2" >> /etc/fstab
   systemctl daemon-reload
   mount /var/lib/postgresql
   findmnt /var/lib/postgresql
   ```
   `findmnt` must show an ext4 device. The disk is formatted as a whole, with no partition table. A reboot brings it back by itself.
4. **Packages.**
   ```
   apt-get update && apt-get install -y postgresql-common curl jq ca-certificates
   /usr/share/postgresql-common/pgdg/apt.postgresql.org.sh -y
   apt-get install -y postgresql-18 pgbackrest
   df /var/lib/postgresql/18/main /var/lib/postgresql
   apt-get install -y debian-keyring debian-archive-keyring apt-transport-https gnupg
   curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' | gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
   curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' > /etc/apt/sources.list.d/caddy-stable.list
   chmod o+r /usr/share/keyrings/caddy-stable-archive-keyring.gpg /etc/apt/sources.list.d/caddy-stable.list
   apt-get update && apt-get install -y caddy=2.11.9
   apt-mark hold caddy
   systemctl disable --now caddy
   ```
   Caddy stays off until step 13: the package starts it with a welcome page on port 80. The `df` line must show one device for both paths, the data disk of step 3. PostgreSQL 18.7 and pgBackRest 2.60.1 come from apt.postgresql.org (PGDG), which has builds for 26.04 (installed on the VM on 22 December 2026). Use PGDG's pgBackRest and not Ubuntu's: managed-identity sign-in needs 2.58, and Ubuntu's version for 26.04 was not checked (assessment). The Caddy version is the one CI validates the Caddyfile with, so a Caddy upgrade changes `deploy-files` in `.github/workflows/ci.yml` in a pull request first. Keep `ca-certificates` installed and updated: Ubuntu Server turns on unattended upgrades by default (seen on the VM on 22 December 2026), so leave them on. The API refuses to start with no root certificates (LUM-77).
5. **Get the first release.** On your own machine, signed in to GitHub, `gh release download vX.Y.Z --repo lumio-pos/lumio-api --pattern 'lumio-*'` saves `lumio-X.Y.Z.tar.gz` and its `.sha256`. The VM itself needs no GitHub token. Copy both with `scp` to the home folder of `<admin user>` on the VM (not `/tmp`, which any local user can write to, while root runs the scripts of what it unpacks), then:
   ```
   mv "/home/<admin user>"/lumio-X.Y.Z.tar.gz* /root/ && cd /root
   sha256sum --check lumio-X.Y.Z.tar.gz.sha256
   tar -xzf lumio-X.Y.Z.tar.gz -C /root
   ```
   The sha256 proves the copy is whole, not who built it, so take both files only from the GitHub Release.
6. **Directories and files.**
   ```
   install -d -m 755 /opt/lumio /opt/lumio/releases
   ln -s /opt/lumio/current/deploy /opt/lumio/deploy
   install -d -m 700 /etc/lumio
   install -d -o postgres -g postgres -m 750 /var/spool/pgbackrest
   D=/root/lumio-X.Y.Z/deploy
   install -m 644 $D/systemd/lumio-*.service $D/systemd/lumio-*.timer -t /etc/systemd/system
   install -D -m 644 $D/systemd/apt-daily-upgrade.timer.d/lumio.conf -t /etc/systemd/system/apt-daily-upgrade.timer.d
   install -d -m 755 /etc/systemd/system/lumio-api.service.d /etc/systemd/system/caddy.service.d /etc/systemd/journald.conf.d /etc/caddy/sites
   install -m 644 $D/caddy/lumio.conf -t /etc/systemd/system/caddy.service.d
   install -m 644 $D/journald/zz-lumio.conf -t /etc/systemd/journald.conf.d
   install -m 644 $D/caddy/Caddyfile -t /etc/caddy
   install -d -m 750 -o root -g postgres /etc/pgbackrest /etc/pgbackrest/conf.d
   install -m 640 -o root -g postgres $D/pgbackrest/pgbackrest.conf -t /etc/pgbackrest
   install -m 640 -o root -g postgres $D/pgbackrest/azure.conf -t /etc/pgbackrest/conf.d
   systemctl daemon-reload && systemctl restart systemd-journald
   systemctl restart apt-daily-upgrade.timer
   ```
   The drop-in moves Ubuntu's unattended upgrades, which can restart PostgreSQL, Caddy and the API, to 04:00 to 04:30 Jakarta time, when shops are closed. `systemctl list-timers apt-daily-upgrade.timer` shows the next run, 21:00 to 21:30 UTC.
7. **SSH guard.** SSH takes keys only, so a failed sign-in is a scanner. fail2ban 1.1.0 comes from Ubuntu. `deploy/fail2ban/lumio.local` bans an address for a day after three failed sign-ins within a day, doubles the ban each time the same address comes back (up to 5 weeks), and sets `mode = aggressive`, which adds the `ddos` and `extra` filters to the default (`filter.d/sshd.conf`, <https://github.com/fail2ban/fail2ban/blob/1.1.0/config/filter.d/sshd.conf>, checked 22 December 2026). It bans port 22 only on purpose: many phones and shops share one carrier address, so a ban on every port could cut tills off from the API. The admin address goes in a second file that stays out of the repository, so you cannot ban yourself while you keep that address (`ignoreip`, <https://github.com/fail2ban/fail2ban/blob/1.1.0/man/jail.conf.5>, checked 22 December 2026). Three failed sign-ins from one address were banned on the VM on 22 December 2026.
   ```
   apt-get install -y fail2ban
   install -m 644 $D/fail2ban/lumio.local -t /etc/fail2ban/jail.d
   printf '[DEFAULT]\nignoreip = 127.0.0.1/8 ::1 <admin address>\n' > /etc/fail2ban/jail.d/site.local
   systemctl restart fail2ban
   fail2ban-client status sshd
   ```
   `<admin address>` is the public IP address you sign in from. The status lists the jail `sshd`. Lift a ban with `fail2ban-client set sshd unbanip <address>`. When you are locked out yourself, run that from the Azure portal (Run command on the VM) or with `az vm run-command invoke --resource-group lumio --name lumio --command-id RunShellScript --scripts "fail2ban-client set sshd unbanip <address>"` (<https://learn.microsoft.com/en-us/cli/azure/vm/run-command>, checked 22 December 2026, not run).
8. **pgBackRest account and cipher pass.** Replace `<account>` with the storage account name.
   ```
   umask 027
   { echo '[global]'; echo 'repo1-azure-account=<account>'; echo "repo1-cipher-pass=$(openssl rand -hex 32)"; } > /etc/pgbackrest/conf.d/site.conf
   chown root:postgres /etc/pgbackrest/conf.d/site.conf
   grep cipher-pass /etc/pgbackrest/conf.d/site.conf
   ```
   Put that cipher pass in the owner's password manager now. **Without it no backup can be read**, and the VM is the only other place that has it.
9. **PostgreSQL.** The restart turns on `archive_mode`.
   ```
   install -m 644 -o postgres -g postgres $D/postgresql/lumio.conf -t /etc/postgresql/18/main/conf.d
   install -m 640 -o postgres -g postgres $D/postgresql/pg_hba.conf /etc/postgresql/18/main/pg_hba.conf
   systemctl restart postgresql@18-main
   sudo -u postgres psql -X -At -c "select count(*) from pg_hba_file_rules where error is not null"   # 0
   sudo -u postgres pgbackrest --stanza=lumio stanza-create
   sudo -u postgres pgbackrest --stanza=lumio check
   ```
10. **Database and roles.** The first `deploy` needs the roles and their passwords, so make them from the unpacked release. The file is read by root's shell, because `postgres` cannot enter `/root`.
   ```
   sudo -u postgres createdb lumio
   sudo -u postgres psql -X -q -v ON_ERROR_STOP=1 --dbname=lumio < /root/lumio-X.Y.Z/db/bootstrap.sql
   set_password() {   # sets a new random password for role $1 and prints it
     local pw; pw=$(openssl rand -hex 32)
     echo "alter role $1 password '$pw'" | sudo -u postgres psql -X -q -v ON_ERROR_STOP=1 --dbname=lumio
     echo "$pw"
   }
   umask 077
   echo "LUMIO_OWNER_DATABASE_URL=postgres://lumio_owner:$(set_password lumio_owner)@127.0.0.1:5432/lumio" > /etc/lumio/owner.env
   echo "LUMIO_OPERATOR_DATABASE_URL=postgres://lumio_operator:$(set_password lumio_operator)@localhost/lumio?host=/var/run/postgresql" > /etc/lumio/operator.env
   echo "LUMIO_DATABASE_URL=postgres://lumio_app:$(set_password lumio_app)@127.0.0.1:5432/lumio" > /etc/lumio/api.env
   sudo -u postgres psql -X -q --dbname=lumio -c "alter role lumio_operator connection limit 2"
   ```
   The 2 connections of `lumio_operator` are one for the API and one for `lumio-admin`. The roles belong to the cluster, so the connection limit holds for every database. It is not in `db/bootstrap.sql`, because the tests run that file in parallel against one shared cluster. `lumio_operator` signs in over the local socket only (`pg_hba.conf`), and the `host=` parameter of its URL names that socket.
11. **Site values (owner).** Append the other variables of the `api.env` table to `/etc/lumio/api.env`. Then:
    ```
    echo 'LUMIO_API_HOST=api.example.com' > /etc/lumio/caddy.env
    echo 'LUMIO_CONSOLE_ORIGIN=https://console.example.com' >> /etc/lumio/operator.env
    umask 022
    ```
    Install the Firebase key as `/etc/lumio/fcm-service-account.json` (root, 0600), then `install -m 644 $D/systemd/lumio-api.service.d/fcm.conf -t /etc/systemd/system/lumio-api.service.d`. Without the key, leave `fcm.conf` out: the API starts with push off and logs a warning, but a unit with a missing credential file does not start at all.
12. **Cloudflare (owner).** The domain `lumiopos.com` is active on Cloudflare, so Cloudflare serves its DNS, and `api.lumiopos.com` points at the VM through Cloudflare's proxy. Every name here is a placeholder: `api.example.com` is the API host. Cloudflare terminates the TLS connection of every client and opens a new one to the VM, so it sees all API traffic in plain text (`research/data-protection.md`, "Cloudflare"). Settled by the session on 22 December 2026 (LUM-104), so the owner can overturn it. Sources are checked 22 December 2026.
    - **DNS.** An `A` record `api`, and one for each other site such as `console`, with the public IP address of the VM and the proxy status Proxied, so visitors get a Cloudflare address and the origin address stays hidden (<https://developers.cloudflare.com/fundamentals/concepts/cloudflare-ip-addresses/>).
    - **Origin CA certificate** (<https://developers.cloudflare.com/ssl/origin-configuration/origin-ca/>). On the VM, make the key and a request, and keep the key readable by root and Caddy only:
      ```
      openssl req -new -newkey rsa:2048 -nodes -subj '/CN=api.example.com' -keyout /etc/caddy/origin.key -out /root/origin.csr
      chown root:caddy /etc/caddy/origin.key && chmod 640 /etc/caddy/origin.key
      cat /root/origin.csr
      ```
      In the dashboard, Origin Server, Origin Certificates, Create Certificate, "Use my private key and CSR": paste the request, list `*.example.com`, which names every site of this VM, and choose the validity (7, 30, 90, 365, 730, 1095 or 5475 days, <https://developers.cloudflare.com/api/resources/origin_ca_certificates/methods/create/>). 5475 days is 15 years. Cloudflare sends no expiry notice for an Origin CA certificate, and `check-cloudflare` alerts 30 days before it ends. Save the certificate as `/etc/caddy/origin.pem` (`chmod 644`). Also keep key and certificate in the owner's password manager: the release tarball and the backups do not carry them.
    - **Origin pull certificate** (<https://developers.cloudflare.com/ssl/origin-configuration/authenticated-origin-pull/set-up/zone-level/>). Cloudflare's addresses are shared by all its customers, and a Worker of another customer can send a forged `CF-Connecting-Ip` to an origin that is not on Cloudflare (<https://developers.cloudflare.com/fundamentals/reference/http-headers/>). The API keys its rate limits by that address, so Caddy accepts only connections that show a client certificate from a CA made for this zone alone. On your own machine, never on the VM:
      ```
      openssl genrsa -aes256 -out origin-pull-ca.key 4096
      openssl req -x509 -new -key origin-pull-ca.key -sha256 -days 5475 -subj '/CN=example.com origin pull CA' -out origin-pull-ca.pem
      openssl req -new -nodes -newkey rsa:4096 -keyout origin-pull.key -subj '/CN=api.example.com' -out origin-pull.csr
      printf 'basicConstraints=CA:FALSE\nextendedKeyUsage=clientAuth\n' > origin-pull.ext
      openssl x509 -req -in origin-pull.csr -CA origin-pull-ca.pem -CAkey origin-pull-ca.key -CAcreateserial -days 730 -sha256 -extfile origin-pull.ext -out origin-pull.pem
      ```
      These are the commands of the Cloudflare page, with the extension file it asks for (run on 22 December 2026, and `openssl verify -purpose sslclient` accepts the result). Copy only `origin-pull-ca.pem` to `/etc/caddy/origin-pull-ca.pem` on the VM (`chmod 644`). In the dashboard, Origin Server, Authenticated Origin Pulls, Zone-level: upload `origin-pull.pem` and `origin-pull.key` (the leaf, not the CA) and switch Zone-level on. Put the CA key with its passphrase and `origin-pull-ca.pem` in the owner's password manager, and delete the leaf key and the request from your machine. Add the notification "Zone-level Authenticated Origin Pulls Certificate Expiration Alert", which writes 30 and 14 days before the leaf expires. The CA lasts 5475 days, the same 15 years as the Origin CA certificate, so that no leaf outlives it: Caddy refuses a leaf under an expired CA (tried with Caddy 2.11.9), and Cloudflare warns about the leaf only. Cloudflare sends no notice for the CA, and `check-cloudflare` alerts 30 days before it ends.
    - **A site added later.** It needs the Caddyfile of a release after `v0.1.0`. When the certificate names `api.example.com` alone, replace it first ("Rotating secrets").
    - **Settings.** SSL/TLS encryption mode Full (strict), after the certificates are on the VM, with Automatic SSL/TLS set to Custom so that Cloudflare does not change the mode by itself (<https://developers.cloudflare.com/ssl/origin-configuration/ssl-modes/full-strict/>: the origin certificate must be in its validity period, chain to a trusted CA (Cloudflare Origin CA counts) and name the host). Always Use HTTPS on (<https://developers.cloudflare.com/ssl/edge-certificates/encrypt-visitor-traffic/>), which Caddy relies on: it opens no port 80, and with Full (strict) Cloudflare connects over HTTP for an HTTP request (same page). Bot Fight Mode off, because it may challenge API and mobile app traffic and no rule can skip it (<https://developers.cloudflare.com/bots/get-started/bot-fight-mode/>). Browser Integrity Check off for the API host with a configuration rule that matches the host name, because it challenges clients with no User-Agent or an odd one (<https://developers.cloudflare.com/waf/tools/browser-integrity-check/>). Leave Pseudo IPv4 at Off (never Overwrite Headers, which replaces `Cf-Connecting-IP` and `X-Forwarded-For` with a made-up Class E address, <https://developers.cloudflare.com/network/pseudo-ipv4/>) and the Managed Transform "Remove visitor IP headers" off (it removes `CF-Connecting-IP`, which Caddy reads, <https://developers.cloudflare.com/fundamentals/reference/http-headers/>). Web Analytics, Manage site, at Disable: the automatic setup, which is on by default, adds a script to every HTML page (<https://developers.cloudflare.com/web-analytics/get-started/>), and the policy of `/docs` blocks it. Leave caching alone: every API answer has `Cache-Control: no-store`, which Cloudflare does not cache (<https://developers.cloudflare.com/cache/concepts/default-cache-behavior/>), and photos go from Blob Storage to the clients without Cloudflare.
    - **Limits to remember** (<https://developers.cloudflare.com/fundamentals/reference/connection-limits/>). Cloudflare ends a request whose answer has not started after 125 seconds (error 524) and a connection that is idle for 900 seconds, and below Enterprise neither can change. The event stream of the owner dashboard sends a keep-alive comment every 15 seconds (axum 0.8.9, `KeepAlive::default()`), so it is never idle. A route that needs over 125 seconds to start answering would fail.

    Caddy turns on strict SNI-Host matching when it requires client certificates (its log says so), so it refuses a request whose Host differs from the TLS server name. Assessment: Cloudflare sends the host of the request as the server name, because the Origin Rules page says that a Host override changes the server name too (<https://developers.cloudflare.com/rules/origin-rules/features/>) and the default itself is not stated there. So make no Origin Rule that overrides only one of the two. The smoke test would show a refusal.
13. **First deploy and start.**
    ```
    systemctl daemon-reload
    /root/lumio-X.Y.Z/deploy/bin/deploy /root/lumio-X.Y.Z.tar.gz
    systemctl enable lumio-api
    systemctl enable --now caddy
    ```
    `deploy` runs the bootstrap file and the migrations, and ends with "lumio-X.Y.Z is running". Caddy starts only when the three files of step 12 are in `/etc/caddy`. It loads the certificate from there, asks no ACME server and opens no port for a challenge.
14. **Better Stack (owner).** One HTTP monitor on `GET https://api.example.com/health/ready`, run from outside the VM. Two heartbeats: one with a period of 1 hour and a grace of 30 minutes for the backup check, one with a period of 5 minutes and a grace of 5 minutes for the journal check. Alerts go by email. The free plan has 10 monitors and heartbeats in all. Then put the two heartbeat URLs in place and start the timers, which fail without them:
    ```
    (umask 077; printf 'LUMIO_HEARTBEAT_BACKUP=<URL>\nLUMIO_HEARTBEAT_JOURNAL=<URL>\n' > /etc/lumio/heartbeats.env)
    systemctl enable --now lumio-backup.timer lumio-check-backup.timer lumio-check-journal.timer lumio-check-cloudflare.timer
    ```
15. **First backup and the smoke test.** `systemctl start lumio-backup.service`, then the "Smoke test" below.
16. **Automatic deploys (owner).** Publishing a GitHub Release deploys it ("Deploy"). Settled by the session on 22 December 2026 (LUM-107), so the owner can overturn it. The commands run on your own machine after `az login` and `gh auth login`, as an admin of the repository. The session ran them on 22 December 2026 with the owner's approval. `<subscription id>` is the subscription of the VM. The sources are checked 22 December 2026.
    - **Who may sign in.** GitHub Free gives a private repository no protected environments and no branch protection (<https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments>), so with an environment name in the subject anyone who may push could reach the VM. The repository customises the subject instead, so that only a release published by the owner signs in (<https://docs.github.com/en/actions/reference/security/oidc>). Code pushed unseen to `develop` or `main` still goes out with the next release that the owner publishes. A run started again keeps the person who started it first as its actor, so the files of a published release must not change afterwards. Immutable releases stop that (<https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases>, <https://docs.github.com/en/rest/repos/repos#enable-immutable-releases>).
      ```
      gh api --method PUT repos/lumio-pos/lumio-api/actions/oidc/customization/sub \
        -F use_default=false -f 'include_claim_keys[]=repo' -f 'include_claim_keys[]=event_name' -f 'include_claim_keys[]=actor_id'
      gh api --method PUT repos/lumio-pos/lumio-api/immutable-releases
      ```
    - **Identity.** A user-assigned managed identity that GitHub Actions signs in to without a secret (<https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation-create-trust-user-assigned-managed-identity>). `sub_claim_prefix` is printed by the first `gh api` below, and for this repository, made after 15 July 2026, it has the form `repo:<owner>@<owner id>/<repository>@<repository id>`. The last command prints the GitHub user id of the owner, who must be the person signed in to `gh`.
      ```
      az identity create --resource-group lumio --name lumio-deploy --location indonesiacentral
      gh api repos/lumio-pos/lumio-api/actions/oidc/customization/sub
      gh api user --jq .id
      az identity federated-credential create --resource-group lumio --identity-name lumio-deploy \
        --name github-release --issuer https://token.actions.githubusercontent.com \
        --audiences api://AzureADTokenExchange \
        --subject '<sub_claim_prefix>:event_name:release:actor_id:<owner user id>'
      ```
      A wrong subject is accepted here and fails at the first sign-in. `azure/login` prints the subject claim before it signs in, so compare that line with the credential.
    - **Role.** A custom role with the one action that `az vm run-command invoke` needs (<https://learn.microsoft.com/en-us/azure/role-based-access-control/custom-roles>, <https://learn.microsoft.com/en-us/azure/virtual-machines/linux/run-command>). It can be assigned in the resource group `lumio`, and it is assigned to the identity at the scope of the VM `lumio` alone.
      ```
      cat > lumio-deploy-role.json <<'EOF'
      {
        "Name": "Lumio Deploy",
        "IsCustom": true,
        "Description": "Runs a command on the VM lumio.",
        "Actions": ["Microsoft.Compute/virtualMachines/runCommand/action"],
        "NotActions": [],
        "AssignableScopes": ["/subscriptions/<subscription id>/resourceGroups/lumio"]
      }
      EOF
      az role definition create --role-definition @lumio-deploy-role.json
      az role assignment create --role 'Lumio Deploy' --assignee-principal-type ServicePrincipal \
        --assignee-object-id "$(az identity show --resource-group lumio --name lumio-deploy --query principalId --output tsv)" \
        --scope "$(az vm show --resource-group lumio --name lumio --query id --output tsv)"
      ```
    - **Repository variables.** They are ids, not secrets, so they are variables (`vars.` in the workflow).
      ```
      gh variable set AZURE_CLIENT_ID --repo lumio-pos/lumio-api --body "$(az identity show --resource-group lumio --name lumio-deploy --query clientId --output tsv)"
      gh variable set AZURE_TENANT_ID --repo lumio-pos/lumio-api --body "$(az account show --query tenantId --output tsv)"
      gh variable set AZURE_SUBSCRIPTION_ID --repo lumio-pos/lumio-api --body "$(az account show --query id --output tsv)"
      ```
    - **What it gives.** Run Command runs a script on the VM as root, so whoever holds this identity is root on the VM. That is why the role is scoped to the one VM and the credential to one kind of event and one person. Tried on 22 December 2026: a push by the owner from a throwaway branch asked for a token, `azure/login` printed the subject with `event_name:push`, and Azure refused it (`AADSTS700213`). Not tried yet: a sign-in from a release and Run Command with this role. The first release after `v0.1.0` shows both.

## Deploy

Publishing the GitHub Release deploys it. `.github/workflows/deploy.yml` starts when a release is published and is not a pre-release (<https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#release>, event `released`, checked 22 December 2026). One run at a time goes, and a second release waits. The job:

1. Signs in to Azure with OpenID Connect as the identity `lumio-deploy` of first-time step 16.
2. Refuses a tag that is not `vX.Y.Z`. Reads the address and the sha256 of `lumio-X.Y.Z.tar.gz` from the release, and asks GitHub for a signed link to it. The link needs no token and ends after minutes, so no GitHub token reaches the VM (<https://docs.github.com/en/rest/releases/assets>, checked 22 December 2026).
3. Sends `deploy/remote-install` to the VM with Run Command (<https://learn.microsoft.com/en-us/azure/virtual-machines/linux/run-command>, checked 22 December 2026). It runs as root: it refuses an older version than the running one, downloads the tarball, writes the checksum file, runs `deploy`, then `check-installed`.
4. Passes only when the output of the VM has the line `exit status: 0`. Run Command answers "Enable succeeded" and `az` exits 0 even when the script fails (tried on this VM on 22 December 2026), and it keeps only the last 4096 bytes of the output, so the script prints its exit status last.
5. Asks `https://api.lumiopos.com/openapi.json` for `info.version`, which must be the version of the release. That proves the new version answers through Cloudflare and Caddy.

When a run is red, the log of "Install on the VM" holds the output of the VM. Fix the cause, then run the job again ("Re-run all jobs", which makes a new signed link). Or install by hand, as below.

- A failure before the switch leaves the running release alone. A release that does not become ready is switched back, its folder is deleted, and the API keeps running. After a failed migration the same release can be run again too, except the first one after `v0.1.0` (see "Limits" below).
- When only the check of the live version failed, run the job again: the script sees that `current` already is the release, skips the install and checks again.
- When the job timed out or was cancelled, the script on the VM goes on: Run Command cannot be cancelled from here and may run for 90 minutes. Wait until it has ended, then run the job again. It skips the install when `current` already is the release.
- After a script that was killed, or a reboot in the middle, delete `/opt/lumio/releases/lumio-X.Y.Z` by hand if `current` does not point at it.
- After a `rollback`, a run for the newer version says "already installed". Run `rollback` again instead. A run for an older version than the running one is refused.
- A release that needs a changed unit or setting to start fails, and its `differs:` lines are never printed. Install that file by hand first, as below, but from the new release: unpack its tarball under `/root` as in first-time step 5 and set `D=/root/lumio-X.Y.Z/deploy`, because `/opt/lumio/deploy` is still the old release.

Each line `differs: <installed file> (deploy/<file>)` is a warning in the run. It says that a file of the release under `deploy/` is not what the VM has installed, or the VM has none. The run installs none of them, and a unit that a release removes stays installed and is not listed. Set `D=/opt/lumio/deploy`, run the install line of the step for the file (step 6, 7, 9 or 11 of first-time setup), then:

| File under `deploy/` | Then |
|---|---|
| `systemd/lumio-api.service`, `systemd/lumio-api.service.d/fcm.conf` | `systemctl daemon-reload`, `systemctl restart lumio-api` |
| other `systemd/*.service` and `*.timer` | `systemctl daemon-reload`, and `systemctl enable --now <timer>` for a new timer |
| `systemd/apt-daily-upgrade.timer.d/lumio.conf` | `systemctl daemon-reload`, `systemctl restart apt-daily-upgrade.timer` |
| `caddy/lumio.conf` | `systemctl daemon-reload`, `systemctl restart caddy` |
| `caddy/Caddyfile` | `install -d -m 755 /etc/caddy/sites`, the `caddy validate` of "Alerts", `systemctl reload caddy`. CI does not know the other sites of this VM, so the check can fail. Then install the older file again (`/opt/lumio/previous/deploy`). |
| `journald/zz-lumio.conf` | `rm -f /etc/systemd/journald.conf.d/lumio.conf`, `systemctl restart systemd-journald` |
| `pgbackrest/pgbackrest.conf`, `pgbackrest/azure.conf` | nothing, pgBackRest reads them at each run (assessment) |
| `postgresql/pg_hba.conf` | `systemctl reload postgresql@18-main` |
| `postgresql/lumio.conf` | `systemctl restart postgresql@18-main`, which ends every open connection |
| `fail2ban/lumio.local` | `systemctl restart fail2ban` |

The scripts and the page of `/docs` need no copy: `/opt/lumio/deploy` follows `current`. The `Content-Security-Policy` of the Caddyfile names the hash of the page's inline script, so when the release changed the page, install the Caddyfile and reload Caddy as well. `sudo /opt/lumio/deploy/bin/check-installed` lists the same files by hand and prints nothing once they match. It lists `fcm.conf` only when it is installed.

Limits:

- `v0.1.0` is installed by hand (first-time steps 5 and 13), because it is the first release and its tag has no `deploy.yml`. The workflow file that runs is the one in the tagged commit, so a change to `deploy.yml` or `deploy/remote-install` takes effect with the release that carries it. A first run also needs first-time step 16.
- Only a release event started by the owner signs in to Azure (first-time step 16). Code pushed unseen to `develop` or `main` goes out with the next release that the owner publishes, so review it before. Immutable releases stop a change of a published release's files.
- `remote-install` stops with a message when `/opt/lumio/deploy/bin/deploy` is not on the VM.
- `deploy` is the one of the running release, so when the first release after `v0.1.0` fails in the bootstrap or the migration, delete `/opt/lumio/releases/lumio-X.Y.Z` by hand before you run the job again.

To deploy by hand:

1. Copy `lumio-X.Y.Z.tar.gz` and its `.sha256` from the GitHub Release to the VM, as in first-time step 5.
2. `sudo /opt/lumio/deploy/bin/deploy lumio-X.Y.Z.tar.gz`.
3. `sudo /opt/lumio/deploy/bin/check-installed`, and install each file it lists as above.

`deploy` checks the checksum and refuses a file name that is not `lumio-X.Y.Z.tar.gz` or a version already installed. It unpacks to `/opt/lumio/releases`, runs `db/bootstrap.sql` (idempotent, and the migration of the operator function needs its role) and the release's `lumio-migrate` as a transient user with the owner credential, points `previous` at the running release and `current` at the new one, restarts the API and waits 30 seconds for `/health/ready`. When the run ends with `current` not pointing at the new release, because the bootstrap, the migration or the readiness check failed, it deletes the new release folder. In the last case it first points both links back and restarts the old release, so after the cause is fixed (a variable missing from `api.env`, say) the same file can be deployed again. It also refuses a `.sha256` file that does not name exactly this tarball. Both scripts run `systemctl reset-failed lumio-api` before a restart: a release that crashes five times in ten seconds leaves the unit at systemd's start limit, where a plain restart fails. Outside the scripts, after a crash loop is fixed, run `systemctl reset-failed lumio-api` yourself. It keeps the three newest releases and never deletes `current` or `previous`. One deploy or rollback runs at a time.

The VM keeps three releases. An older one is still on its GitHub Release.

## Rollback

`sudo /opt/lumio/deploy/bin/rollback` swaps `current` and `previous`, restarts the API and waits for ready. It runs no migration, and the API never checks migrations (only `lumio-migrate` applies them), so an older binary starts against a newer schema. Whether it starts depends on the schema alone. The rule (assessment): a migration works with the previous binary, or it ships over two releases, so a release can be rolled back. A release with a migration the previous binary cannot live with is never deployed in one step. To go forward again, run `rollback` once more. A rollback leaves the installed units, the Caddyfile and the PostgreSQL and pgBackRest files as they are. When the release you leave changed one of them under `deploy/`, install the older copy from the `deploy/` folder of the release you return to, as in first-time step 6 (the units, Caddy, journald and pgBackRest), step 7 (fail2ban) and step 9 (PostgreSQL), then `systemctl daemon-reload`. A change to `lumio.conf` under `postgresql/` needs `systemctl restart postgresql@18-main`, which ends every open connection, a change under `fail2ban/` needs `systemctl restart fail2ban`, and a change to the Caddyfile needs `systemctl reload caddy`. The Caddyfile of `v0.1.0` serves the API host only, so keep the newer one when the VM has another site. The page of `/docs` goes back with the release, so without the older Caddyfile it can stay blank.

Never roll back to `v0.1.0` once a shop sells with the release after it (`select count(*) from sale` is above 0). Fix forward with a patch release. `v0.1.0` starts on the newer schema, but the tills then send and expect what it does not know: it parks a pushed `refund.create` for good (`E-200002`), gives the `cash_refund` of a refund an id of its own, so the till counts that cash twice, sends every item again without `saleKind`, and counts the amount of a top-up as sales. Settled by the session on 23 December 2026 (LUM-155). A discount of the kind `buy_get` closes this way back too, before any sale: `v0.1.0` does not know the kind, so `/discounts` and the pull of every till of that shop answer 500 while one is stored, and it cannot be switched off there.

A release that adds a permission needs one more step, because an older binary's Owner holds only the names that binary knows. It refuses the Owner, with `E-130005`, every action on a role, or on a staff member whose role, that holds the new name. After a rollback to a release without `sales.manual-price` and `expenses.manage` (added by LUM-133 and LUM-136), run this and keep the list that it prints, each role with the names it had:

```
sudo -u postgres psql -X -v ON_ERROR_STOP=1 --dbname=lumio -c "update role set permissions = array_remove(array_remove(permissions, 'sales.manual-price'), 'expenses.manage'), version = version + 1 where not is_owner and permissions && array['sales.manual-price', 'expenses.manage'] returning tenant_id, id, old.permissions"
```

Before you go forward again, give each name back to the roles of the list that had it, and to no other. The migrations count as applied and do not run again:

```
sudo -u postgres psql -X -v ON_ERROR_STOP=1 --dbname=lumio -c "update role set permissions = array_append(permissions, '<name>'), version = version + 1 where (tenant_id, id) in (('<tenant_id>', '<id>'))"
```

A shop that signed up while the older release ran has a Cashier role without refunds and stock, because that release makes the roles of its own template. Run the statements of `migrations/20261224900002_let_cashiers_refund_and_record_stock.sql` once more after you went forward. They change only a role that lacks one of the three.

A release that adds an entity to the pull needs a step too. An older binary answers 500 to a till that still holds a cursor of its own and reads a change it does not know. After a rollback run this with the names that the older release does not know, of `ingredient` (added by LUM-298) and `sale_refund` (added by LUM-306):

```
sudo -u postgres psql -X -v ON_ERROR_STOP=1 --dbname=lumio -c "delete from sync_change where entity in ('ingredient', 'sale_refund')"
```

The older release stamps no change of these records. So after you went forward again run this, and every till downloads everything once:

```
sudo -u postgres psql -X -v ON_ERROR_STOP=1 --dbname=lumio -c "update tenant_change_seq set v = v + 1, purged_through = v + 1"
```

A restore after a rollback uses `db/after_restore.sql` of the newer release, not of the one that runs. The older file does not know the newer tables, so it would leave in the restored database what they hold, such as the codes and the sign-ins under way of Lumio staff (LUM-361).

After a rollback to a release before the sign-in with an email code (LUM-361), put the older `lumio-console` back as well: that release needs a password to finish a set-up. It shows a person who was set up without a password as without access and does not let them in. Send that person a new set-up link, and they choose a password. Everybody else signs in with the password as before.

## Backup

`lumio-backup.timer` runs `lumio-backup.service` at 02:00 Jakarta time as the `postgres` user, with a delay of up to 10 minutes. `Persistent=true` runs a missed night when the VM comes back. The script makes a full backup on Sunday (Jakarta) and a differential one on the other days, then `pgbackrest check`. A backup waits for the next spread checkpoint to begin, so a run takes a few minutes even on a tiny database. One timer carries both, so a catch-up after downtime cannot start two backups that fight over the lock. Four fulls are kept (4 weeks, assessment). WAL goes to the repository all day with `archive_timeout = 300`.

Data of a deleted tenant (LUM-71) stays in the backups until they expire, so up to 4 weeks after the deletion and longer with WAL. Say so in the privacy answer to a tenant that asks.

- Run one by hand: `sudo systemctl start lumio-backup.service`, then `journalctl -u lumio-backup`.
- List them: `sudo -u postgres pgbackrest --stanza=lumio info`.

The alerts are under "Alerts".

## Growing the data disk

A disk can grow and never shrink, so start small and grow when `df -h /var/lib/postgresql` passes about 70 % (assessment). The CLI option is `az disk update --size-gb` (<https://learn.microsoft.com/en-us/cli/azure/disk>, <https://learn.microsoft.com/en-us/azure/virtual-machines/linux/expand-disks>, checked 22 December 2026, not run). The page says a Premium SSD v2 grows with the VM running when the VM uses an NVMe controller. This VM uses SCSI (`az vm show`, `storageProfile.diskControllerType`, read on 22 December 2026), so stop the VM first, which takes the API down meanwhile (assessment). A v2 disk takes any whole number of GiB.

```
az vm deallocate --resource-group lumio --name lumio
az disk update --resource-group lumio --name lumio_db --size-gb 64
az vm start --resource-group lumio --name lumio
```

Then on the VM, as root. The disk has no partition, so `resize2fs` grows the file system on the device itself, and it works while the disk is mounted:

```
resize2fs /dev/disk/azure/data/by-lun/0
df -h /var/lib/postgresql
```

The price follows the size at $0.000119 a GiB an hour, and the 3,000 IOPS and 125 MB/s stay included (<https://prices.azure.com/api/retail/prices>, checked 22 December 2026). A larger size does not raise them: `--disk-iops-read-write` and `--disk-mbps-read-write` of the same command do, at a price.

## Restore drill

Monthly, off the VM (a drill does not run on the production VM: it would take the CPU and the page cache of production and risk touching the real repository). Use a throw-away VM of the same size with the same packages, or a laptop with the same PostgreSQL 18 and pgBackRest.

1. Make a read-and-list SAS for the `backups` container that ends after 3 days (`--permissions rl --expiry`, as for the photos in "Rotating secrets"). It cannot be deleted before that without a new account key. In `/etc/pgbackrest/conf.d/site.conf` of the drill machine put `repo1-azure-account=<account>`, `repo1-azure-key-type=sas`, `repo1-azure-key=<SAS>` and `repo1-cipher-pass=<the cipher pass>`, and `azure.conf` without its `key-type` line.
2. Restore into an empty data directory and time it: `time pgbackrest --stanza=lumio --archive-mode=off restore`. `--archive-mode=off` is not optional: without it the drill cluster, which has `archive_mode = on` from `lumio.conf`, would archive a new timeline and its history file into the production repository wherever the credential can write, and a later real restore could follow that timeline. That time is the RTO measurement, with the time to bring a VM up added. The target is 4 hours.
3. Start the cluster and wait until `select pg_is_in_recovery()` says `f`.
4. Run `deploy/drill/counts.sql` against the restored database and against production, and compare per-tenant row counts: `psql -X -At -F'|' --dbname=lumio -f counts.sql`. A difference is expected for the rows written after the last archived WAL (at most 5 minutes). Explain each one in the drill notes.
5. Write the date, the pgBackRest version, the restore time and the differences in the owner's drill log.

CI runs the same cycle on every pull request, on a throw-away container (`restore-drill`, `deploy/drill/`). It proves the configuration files and the restore logic. It does not prove Azure, the managed identity or the real restore time.

## Real restore

Recovery objective: RPO 5 minutes, RTO 4 hours (stack layer 17). The RPO holds only while WAL archives at least that often, which `check-backup` watches.

If the old VM or its disk `lumio_db` still exists, keep the disk and never format it: it can hold writes newer than the last archived WAL. Give the new VM and the new disk other names in every command below. When the old VM still runs, deallocate it first (`az vm deallocate --resource-group lumio --name lumio`), or its WAL and backups go into the same repository as those of the new one.

On a new VM, do first-time steps 1 to 8 (in step 2 only the VM, its data disk, its network rules and its role, because the storage account and its containers exist, with step 3 on the new empty data disk before the packages, and with `site.conf` of step 8 carrying the same cipher pass), then install the two PostgreSQL files of step 9 without starting anything and leave out `stanza-create` and `check`: the new cluster has another system identifier than the repository, so `stanza-create` would fail, and with `archive_mode` on it would push foreign WAL. Then restore, and run `check` last:

```
systemctl stop postgresql@18-main
sudo -u postgres pgbackrest --stanza=lumio --delta restore
systemctl start postgresql@18-main
until [[ $(sudo -u postgres psql -X -At -c 'select pg_is_in_recovery()') == f ]]; do sleep 5; done
sudo -u postgres pgbackrest --stanza=lumio check
sudo -u postgres psql -X -q -v ON_ERROR_STOP=1 --dbname=lumio < /root/lumio-X.Y.Z/db/after_restore.sql
```

That replays every archived WAL. For a point in time, add `--type=time --target='2027-01-20 10:00:00+07' --target-action=promote`. Wait for the loop to end before `check` and before `set_password` below. An error that repeats for minutes means PostgreSQL is not up: read its log in `/var/log/postgresql`. Then do first-time steps 10 (only from `set_password` on: the restored cluster already has the roles and databases) to 14 (the monitors exist, so only `heartbeats.env` and the timers), with step 12 reduced to the A records, which now point at the new public IP address, and the three files of `/etc/caddy`, from the owner's password manager or made again as in step 12. Install each other site again from its repository. The last command moves the change counters ahead, so that no till misses a change after the restore (`docs/contract/sync.md`, "Restore"), and the invoice numbers, so that a number a tenant already saw is not issued again. It also ends every access of Lumio staff ("After a restore" below). Run it before the first deploy of first-time step 13, which starts the API, and again after each restore. The tarball of v0.1.0 does not have the file yet, so with that release take it from the repository. Settled by the session on 22 December 2026 (LUM-111).

A new VM needs the role assignment of first-time step 16 again. With another name, also change `.github/workflows/deploy.yml`, which names the VM `lumio`. That takes effect with the release that carries it.

After a restore:

- The job `delete_lapsed_tenants` (LUM-71) deletes again any tenant that was due, because its subscription dates came back with the restore. A tenant that was deleted after the restore point is back with its rows, and its photo files in the `photos` container are gone. Tell the tenant.
- Everything entered online after the restore point is undone, and no till sends it again: refunds and stock entries made in the back office, the costs of the shop, catalogue, settings, staff, revokes, password changes and photos. Tell the tenants to repeat them, the revokes first, and the refunds once the tills have pushed again. After the stock entries they count the shelves again: a delivery that is entered again counts as new, also when a count that a till sent again has found it already. A till sends its own refunds again. One that arrives before the sale of another till counts only in its shift until the till sends it again, once a day, so read the sales reports of the lost minutes a day after all tills have pushed. A photo replaced more than two hours before the restore has lost its old files and must be uploaded again.
- A till that refreshed its token after the restore point gets `E-170004` and can neither push nor pull. Tell the tenants: a manager makes a new code for that device (`createEnrolmentCode` with `deviceId`), the till enrols again, keeps its outbox and then pushes. After a restore to a point more than 15 minutes back, expect this for every till that was online.
- A till sends the operations and the stock records of the lost minutes again after its next pull (`docs/contract/sync.md`, "pullChanges", "Restore"). It keeps them for 14 days (`contract/questions.md`, row 12).
- The operations of a till that enrolled again after the restore point are quarantined (`E-200003`) and are in no report: look for them in `sync_quarantine`. A till that enrolled for the first time after it needs a code for a new device. What it had not sent is quarantined the same way, and what it had sent stays on the till only.
- A payment entered after the restore point is undone, so the shop can be in `read_only` again. Look up each transfer on the bank statement as in "lumio-admin" and run `mark-invoice-paid` again for each invoice that is still `open`. When the number no longer exists, replace the `where` condition of the query with `i.buyer_name = '<shop name>'` and use the open invoice of that shop, which the hourly job issues again if it was lost. When the command then says that the transfer date is before the invoice was issued, pass its `issued_on`.
- Nobody has access to the console of Lumio staff after a restore, because the restore brings back people who were removed since. The log of the lost time is gone too, so ask every Owner whom they removed or gave another role since the restore point. Run `owner-link` for yourself ("lumio-admin"), remove those people again, check the role of each person and what each role may do, then send the others a new link.
- Run the smoke test.

### One tenant's data, while production runs

A tenant cannot be restored alone from the pooled cluster (stack layer 17), so restore to a point in time on a second VM and copy its rows by hand. **That VM must not write into the repository.**

- Do first-time steps 1 to 8 with other names, but give it no role on the storage account. Make the read-and-list SAS and change `site.conf` and `azure.conf` as in step 1 of the restore drill. Install the two PostgreSQL files of step 9 without starting anything.
- Restore and start:
  ```
  systemctl stop postgresql@18-main
  sudo -u postgres pgbackrest --stanza=lumio --delta --archive-mode=off --type=time --target='2027-01-20 10:00:00+07' --target-action=promote restore
  systemctl start postgresql@18-main
  until [[ $(sudo -u postgres psql -X -At -c 'select pg_is_in_recovery()') == f ]]; do sleep 5; done
  ```
- No `stanza-create`, no `check`, and no first-time steps 10 to 14, so no API, job or backup timer runs there.
- When the rows are copied, delete the VM and its disks.

## Rotating secrets

| Secret | Steps |
|---|---|
| A value in `api.env`, such as the Resend key | Edit the line, `systemctl restart lumio-api`. |
| `lumio_app`, `lumio_owner` or `lumio_operator` password | `alter role <role> password '<new>'` as `postgres`, edit the matching env file, restart the API for `lumio_app`. The password of `lumio_operator` is in `operator.env` and in `api.env`: edit both and restart the API. A routine change ends here. Only when the password leaked, go on, because a new password ends no open connection and undoes nothing. End the connections of the role: `sudo -u postgres psql -X --dbname=lumio -c "select pg_terminate_backend(pid) from pg_stat_activity where usename = '<role>'"`. With `lumio_operator` somebody can have added a person, a session or a set-up link. So run `sudo -u postgres psql -X --dbname=lumio -c 'delete from platform_staff'`, which removes everybody of Lumio staff with their sessions, links and codes, check what each role may do, run `owner-link` for yourself ("lumio-admin") and invite the others again. They can also have marked invoices paid, so compare the `invoice.mark_paid` entries of `platform_audit` since the leak with the bank statement. With `lumio_owner` somebody can have changed every table, function and grant, the log included, so restore to a point before the leak ("Real restore"). |
| Photo container SAS | Make a new SAS for `photos` with permissions `racwd` and a long expiry, on your own machine: `az storage container generate-sas --account-name <account> --name photos --permissions racwd --https-only --expiry <YYYY-MM-DD> --output tsv`. The CLI signs it with the account key, which it looks up itself. Put it in `LUMIO_PHOTO_CONTAINER_SAS`, restart the API. Renew it before it ends: it is the owner's recurring task. |
| Firebase key | Replace `/etc/lumio/fcm-service-account.json` (root, 0600) and restart the API. |
| `LUMIO_CONSOLE_KEY` | Only when it leaked. It is in `api.env` and in the owner's password manager. The second factor and the recovery codes of Lumio staff are worked out with it, so a new key ends all of them, and nobody can sign in to the console before a new set-up. Put the output of `openssl rand -hex 32` in both places and restart the API. A new key ends no session that is open, so end them all: `sudo -u postgres psql -X --dbname=lumio -c 'delete from platform_session'`. Run `owner-link` for yourself ("lumio-admin") and finish the set-up, then send everybody else a new set-up link from the console. |
| Heartbeat tokens | Make a new heartbeat in Better Stack, edit `heartbeats.env`, delete the old one. The scripts read the file at each run. |
| pgBackRest cipher pass | It cannot change on an existing repository. Set a new `repo1-path` (for example `/lumio-2`) and a new cipher pass in `azure.conf` and `site.conf`, run `stanza-create` and a full backup, then delete the old path once the new repository holds all you need to keep. |
| Origin CA certificate | Cloudflare sends no expiry notice for it, and `check-cloudflare` alerts 30 days before it ends. Make a new key and certificate as in first-time step 12, but write them as `origin.key.new` and `origin.pem.new` in `/etc/caddy` (same owners and modes), because the command there overwrites the key in use. Then `mv` them over the old ones and `systemctl reload caddy`. A reload loads the new files and keeps open connections (assessment). Check with the smoke test and open each other site, renew the copies in the password manager, and revoke the old certificate in the dashboard last. |
| Origin pull certificate | The leaf lasts 730 days, and Cloudflare writes 30 and 14 days before it ends. Make a new leaf from the same CA (the last three commands of first-time step 12), or follow the next row when the CA key is gone. Upload it, check that it is active, then delete the old one (<https://developers.cloudflare.com/ssl/origin-configuration/authenticated-origin-pull/set-up/manage-certificates/>, checked 22 December 2026). Cloudflare uses the newest. The VM needs no change. |
| Origin pull CA | It lasts 5475 days (15 years). Cloudflare sends no notice, and `check-cloudflare` alerts 30 days before it ends. Make a new CA and leaf. Append the new CA certificate to `/etc/caddy/origin-pull-ca.pem` and `systemctl reload caddy`: the file may hold both, and a client certificate of either passes (tried with Caddy 2.11.9 on 22 December 2026). Upload the new leaf, check the smoke test, then take the old CA out of the file and reload. |
| Storage account access | The VM's managed identity holds no key. Removing its role cuts off backups, so the role stays. |

A secret that leaked is rotated at once, and the journal and the heartbeat monitors are checked for use in between.

## lumio-admin

Lumio staff mark an invoice paid in the console, or with `sudo /opt/lumio/deploy/bin/lumio-admin mark-invoice-paid --invoice INV-100001 --paid-on 2027-01-20 --staff "<your own name>" --reference <transfer reference>`. The command runs the binary of the running release as a transient user with `operator.env`, so the credential never reaches a shell. `--staff` is free text that goes into the audit row: use your own name. `sudo` logs who ran it. The refusals are in `docs/contract/billing.md`, "Mark invoice paid".

Look the invoice up first. Paid is final, the command asks for no amount, and an open invoice can change its total under the same number:

```
sudo -u postgres psql -X --dbname=lumio -c "select i.number, i.status, i.buyer_name, i.billing_interval, (i.issued_at at time zone 'Asia/Jakarta')::date as issued_on, sum(l.quantity * l.unit_amount) as total from invoice i join invoice_line l on l.tenant_id = i.tenant_id and l.invoice_id = i.id where i.tenant_id in (select tenant_id from invoice where number = 'INV-100001') group by i.tenant_id, i.id order by i.issued_at"
```

It lists every invoice of that shop, so the open one shows also when the transfer names an older number. Mark an invoice paid only when it is `open`, its `buyer_name` is the shop that paid and its `total`, which includes any pro rata lines (LUM-75), is the amount transferred.

`sudo /opt/lumio/deploy/bin/lumio-admin owner-link --email owner@example.com --name "<name of the Owner>" --staff "<your own name>"` makes the first Owner of the console of Lumio staff, and gives an Owner without access a new start. It ends every access that the person had and prints one set-up link, which works once and for 24 hours. The link is a credential: open it at once and put it in no chat. It opens a page of the console, so run the command only when `https://console.example.com/setup` loads. When the command ends without a link, correct what its message names and run it again: a new link replaces the one before it, so a second run does no harm. A server set up before `LUMIO_CONSOLE_ORIGIN` existed needs that line first, in a root shell: `echo 'LUMIO_CONSOLE_ORIGIN=https://console.example.com' >> /etc/lumio/operator.env`. The rules are in `docs/contract/platform.md`, "First Owner and an Owner without access".

## Alerts

All alerts are emails from Better Stack.

| Alert | Cause and first step |
|---|---|
| The monitor of `/health/ready` is down | The API or the database is down, or Caddy. `systemctl status lumio-api caddy postgresql@18-main`, then `journalctl -u lumio-api -n 100`. |
| The backup heartbeat is late | `lumio-check-backup.service` failed: run `sudo systemctl start lumio-check-backup.service` and read its `ALERT:` lines. They say more than 256 MiB of WAL waits in `pg_wal` to be archived, the newest backup is over 26 hours old, the newest backup has errors (damaged pages: `journalctl -u lumio-backup` names the files), or the last WAL archive failed. Look at `pgbackrest info` and `journalctl -u postgresql@18-main`. |
| The journal heartbeat reports a failure | `check-journal` found a new `ERROR` line of the API, a restart of the API or of Caddy by itself, a failed unit, or the system disk or the data disk over 85 %. Read `journalctl -u lumio-check-journal -n 20` for which, then the cause. A failed unit stays in the check until its next successful run, or `systemctl reset-failed <unit>`. |
| The journal heartbeat reports `failed units: lumio-check-cloudflare.service` | `check-cloudflare` found that the IPv4 ranges Cloudflare publishes differ from `trusted_proxies` in the installed Caddyfile, could not read the list, or found `origin.pem` or `origin-pull-ca.pem` ending within 30 days or unreadable. `sudo systemctl start lumio-check-cloudflare.service` prints the `ALERT:` lines. For a changed list follow "When Cloudflare's ranges change" below. |
| No ping at all from the journal heartbeat | The timer or the VM is down, or `check-journal` itself fails: read `journalctl -u lumio-check-journal -n 20`. |

An incident resolves by itself at the next good run. The email is the record.

When Cloudflare's ranges change, do all of this the same day. The failed unit keeps the journal heartbeat failing until `lumio-check-cloudflare.service` runs clean, so the alert stays until step 4 is done:

1. Change the network rules first (`az network nsg rule update`, first-time step 2), so traffic from the new range is not dropped. A range that is gone leaves the rules in the same step.
2. On the VM, edit the `trusted_proxies static` line of `/etc/caddy/Caddyfile` to the new list by hand, then `(set -a; . /etc/lumio/caddy.env; runuser -u caddy -- caddy validate --adapter caddyfile --config /etc/caddy/Caddyfile)` and `systemctl reload caddy`. The check runs as the user of the service, because root also passes a file that Caddy cannot read.
3. `sudo systemctl start lumio-check-cloudflare.service` ends with no output.
4. Only then open the pull request that changes the same line in `deploy/caddy/Caddyfile`, so the next release does not undo step 2. CI adds the first address of the list (`173.245.48.1`) to the runner, so a change that drops that range needs the address in the `deploy-files` job changed too.

Why the order and the speed: a request from a range that Caddy does not trust yet still reaches the API, but Caddy then gives the API the Cloudflare address, so every client behind that range shares one rate-limit budget and shops can get 429 (assessment). A range that the network rules lack cuts those clients off, which is why the rules come first.

`check-cloudflare` reads <https://www.cloudflare.com/ips-v4> once a day. A failed download is tried again every minute for 5 minutes, so a short outage raises nothing. A run that still fails alerts with `could not read`, and the failed unit stays in the journal check until the next good run, so start the unit again by hand when the network is back. It checks the IPv4 list only, because the VM has no public IPv6 address. It also alerts when `/etc/caddy/origin.pem` or `/etc/caddy/origin-pull-ca.pem` ends within 30 days or cannot be read: replace the certificate as in "Rotating secrets". Of a bundle in `origin-pull-ca.pem` it reads the first certificate.

Notes on what can raise the journal alert:

- A restart of the API or of Caddy by itself (`Restart=on-failure`) after a crash, a panic or an OOM kill. Both are back within seconds, so the monitor of `/health/ready` rarely sees it, and the lines systemd and Rust write about a crash of the API are not JSON. `check-journal` keeps the last sum of `NRestarts` of the two units in `/var/lib/lumio-check-journal/restarts` and alerts when it rises. A restart by hand resets the count of its unit, so it never alerts. Find the cause with `journalctl -u lumio-api -u caddy -b` and `journalctl -k | grep -i oom`. An OOM kill means `MemoryMax` or the VM's memory is too low: record it in the memory measurements of the launch checklist.
- `operation quarantined` means that the server set an operation of a till aside and did not book it, so a sale can be missing from the reports. The next good run resolves the incident and the journal drops the line within 30 days, so act on the email. Find the line with `sudo journalctl -u lumio-api | grep 'operation quarantined'`, then read the operation with its `tenant_id` and `op_id`. One line stands for all operations that one push added: `count` says how many and `codes` why, and `op_id` is the first. The query also lists the others, which have the same till and `received_at`:
  ```
  sudo -u postgres psql -X --dbname=lumio -c "select received_at, op_id, code, operation from sync_quarantine where (tenant_id, device_id, received_at) in (select tenant_id, device_id, received_at from sync_quarantine where tenant_id = '<tenant_id>' and op_id = '<op_id>') order by id"
  ```
  For a sale, tell the shop its total and tenders. `E-200002` and `E-200003` mean that the server cannot read what the till app sent. A fixed app sends the sale again as a new operation, with a new operation `id` and the next sequence (`E-200003` with the field `createdEpoch` after a restore is the case under "Real restore"). `E-200004` means that the server already holds that id or sequence with other content, or that sale from another till. Nobody inserts the sale by hand. A till that sends the same operation again adds no row and no line.
- `quarantine budget spent` means that the tills of one shop had 64 MiB of operations set aside within 24 hours (LUM-249). Until rows pass 24 hours, a till of that shop whose next operation cannot be read keeps it and everything after it, and tries again every 15 minutes, so its sales are missing from the reports. Nothing is lost, and other shops notice nothing. Each try logs `operation not taken` at `WARN`, which raises no alert. Find the till and the cause with the `tenant_id` of the line:
  ```
  sudo -u postgres psql -X --dbname=lumio -c "select device_id, code, count(*), pg_size_pretty(sum(stored_bytes)) as size, max(received_at) as last from sync_quarantine where tenant_id = '<tenant_id>' and received_at > now() - interval '24 hours' group by 1, 2 order by sum(stored_bytes) desc"
  ```
  A normal till never gets there, so it is a broken app or a till that is not used as one. Ask the shop, and for a broken app fix the app. The budget frees itself, and the line can come again while the cause lasts. Delete no rows: they can be the only copy of a sale.
- `a staff account of the console is locked for 15 minutes after 5 sign-ins with one right factor` means that somebody had one factor of a member of Lumio staff right five times, and the other one wrong: the password, a code from the mailbox or the second factor. The email address alone does not lock an account. Find the person with the `staff_id` of the line:
  ```
  sudo -u postgres psql -X --dbname=lumio -c "select name, email from platform_staff where id = '<staff_id>'"
  ```
  Ask the person. When it was them, they wait the 15 minutes. Reach them by another way than email, because a stranger may read the mailbox, and a set-up link sent there would hand over the account. When it was not them, look at the entries `staff.sign_in_failed` in the log of the console: they show the client address of each try, the part that was wrong (`factor`) and how it began (`firstStep`). The person secures the mailbox first, with a new password there and every other device signed out. Then send them a new set-up link, which ends the password, the authenticator app, the recovery codes and every session at once. When the mailbox cannot be made safe at once, remove the account, which ends every access. The only Owner can be neither removed nor sent a link: run `owner-link` for that person, which sends no email ("lumio-admin").
- `a staff account of the console got 30 sign-in codes by email in 24 hours and gets no more for now` means that somebody asks for codes for a member of Lumio staff again and again. It gives nobody access, but it closes the way in by email for that person. Find the person with the `staff_id` of the line, with the query above, and ask them by another way than email. They sign in with their password if they have one. Otherwise an Owner sends a new set-up link, which starts the count again and signs the person in, and for the only Owner it is `owner-link`. The API does not log who asked.
- Every `ERROR` event of the API is a fixed message, and client text never becomes an `ERROR` (browser reports log at `info`). The check reads the exact `level` field of each JSON line and ignores a line that is not JSON. No log text leaves the VM.
- A 503 answer is logged as `response failed` at `WARN`, so a busy answer (the export slot, the dashboard streams, the photo uploads) raises no alert. The causes that need a person log an `ERROR` line of their own: an unreachable database, a statement timeout, a photo storage that refuses a file. `stopped to end a deadlock` is a `WARN`, because the client sends the request again (LUM-323). A failing `/health/ready` is left to its monitor.
- `a setting is wrong, so the console of Lumio staff is off` comes once at each start of the API while one of the three console settings in `api.env` has a mistake. The field `error` names the setting and never shows its value. Correct that line and run `systemctl restart lumio-api`. The shops notice nothing in the meantime. A value of the right form that does not work, such as an old password in `LUMIO_OPERATOR_DATABASE_URL`, gives no such line: the routes of the console answer 503 and log `database unavailable`.
- A tenant whose deletion fails (LUM-71, `delete_lapsed_tenants`) logs `job failed` at `ERROR` once a day until someone fixes it, so this alert catches it. Look for the tenant in the log and at the photo container.
- The first run of the check reads the journal from its start, so a new VM may alert once for a past error.
- The journal holds at most 1 GiB and 30 days (`deploy/journald/zz-lumio.conf`), and it forwards nothing to `/var/log/syslog`. 1 GiB covers about 4.7 hours of a browser-error flood at the measured 3.6 MB a minute (assessment).

## Smoke test

After the first deploy and after a change to the unit or to Caddy. The sign-up and the keying steps need the real host, so run them from outside the VM.

1. `systemctl is-active lumio-api caddy postgresql@18-main` prints three times `active`. `curl -fsS https://api.example.com/health/ready` answers 200, through Cloudflare. `timedatectl show -p NTPSynchronized --value` prints `yes`: with a clock that is a minute off, no code of an authenticator app passes, so nobody can sign in to the console.
2. **Sign-up mail.** A real sign-up at the web back office with an address you can read delivers its code (LUM-77: the TLS roots are readable by the unit).
3. **Push.** `journalctl -u lumio-api -b | grep 'push alerts are off'` finds nothing once `fcm.conf` is installed (LUM-67).
4. **One listener.** The API connects its listener lazily, so the count is 0 until a stream opens. With one owner-app dashboard stream open, and with 50 open, `sudo -u postgres psql -X -At -c "select count(*) from pg_stat_activity where application_name = 'lumio-api-listen'"` prints `1` (LUM-66).
5. **OOM protection.** The postmaster has `oom_score_adj` -900 and a backend 0: `cat /proc/$(head -1 /var/lib/postgresql/18/main/postmaster.pid)/oom_score_adj` and the same for the pid of one row of `pg_stat_activity`. Debian's `pg_ctlcluster` sets both, so nothing of ours does. -900 and not -1000 is accepted: in an extreme out-of-memory case the postmaster can still be killed.
6. **Client keying.** Cloudflare is the peer of Caddy, which takes the client address from `Cf-Connecting-Ip` for such a peer and gives the API that one value in `X-Forwarded-For` (`trusted_proxies` in the Caddyfile). From outside the VM:
   ```
   for i in $(seq 1 21); do curl -s -o /dev/null -w '%{http_code}\n' -X POST -H 'Content-Type: application/json' -d "{\"email\":\"smoke$i@example.com\"}" https://api.example.com/auth/request-password-reset; done
   ```
   The 21st answer is 429: the limit is 20 an hour for each client address (LUM-39), and the 21 email addresses differ, so no per-address limit interferes. The same request from a second internet connection, such as a phone on mobile data, is not 429. That second test cannot tell a client address from a Cloudflare address when both connections reach the same Cloudflare address. The API log shows no address, so the proof of the header handling is the CI test with the real Caddyfile (`deploy-files`).
7. `sudo systemctl stop lumio-api` returns in under 15 seconds, then `sudo systemctl start lumio-api`.
8. **Caddy reload.** `sudo systemctl reload caddy` succeeds. Caddy's admin API listens on the socket `/run/caddy/admin.sock` (`admin` in the Caddyfile, `RuntimeDirectory=caddy` in the drop-in), which only `caddy` and root can open, so no other process of the VM can load a new configuration. `ls -l /run/caddy/admin.sock` shows it owned by `caddy`.
9. **Credentials.** With `fcm.conf` installed, `sudo systemctl show -p Environment lumio-api` lists `LUMIO_FCM_SERVICE_ACCOUNT_FILE=/run/credentials/lumio-api.service/fcm-service-account.json` and the unit is active. A unit stuck in `activating` with `LUMIO_FCM_SERVICE_ACCOUNT_FILE cannot be read` in its journal means systemd did not deliver the credential file: check `/etc/lumio/fcm-service-account.json` exists and is readable by root.
10. **Data disk and SSH guard.** `findmnt /var/lib/postgresql` shows an ext4 device, and `df /var/lib/postgresql/18/main` names the same one. `sudo fail2ban-client status sshd` lists the jail. After a reboot (`sudo systemctl reboot`) the disk, PostgreSQL and fail2ban come back by themselves, as they did on the VM on 22 December 2026.
11. **Cloudflare.** From outside the VM:
    - `curl -sS -m 10 -k https://<public IP address>/health/ready` and the same with `http://` end with a timeout (curl exit 28): the network rules drop every address but Cloudflare's. `curl -sSI http://api.example.com/health/ready` answers a redirect to `https://` from Cloudflare.
    - With an owner-app access token: `curl -sN -m 150 -H "Authorization: Bearer <token>" https://api.example.com/owner-dashboard/events` prints a `dashboard` event and a comment line every 15 seconds and ends only when curl's own 150 seconds are up (exit 28), past the 125 seconds after which Cloudflare ends an answer that has not started (error 524). If it ends earlier, a setting between Cloudflare and Caddy cuts the stream.
    - `curl -sSI https://api.example.com/health/ready` shows `cache-control: no-store`.
    - `curl -sSI https://api.example.com/docs` answers 200 with a `content-security-policy` header, and `curl -sSI https://api.example.com/docs/` redirects to `/docs`. In a browser the page lists the operations of `/openapi.json` and the console shows no policy error. The browser loads the Scalar script from `cdn.jsdelivr.net`.
    - On the VM, `curl -sS -k --resolve api.example.com:443:127.0.0.1 https://api.example.com/health/ready` fails with a TLS alert about a missing certificate, because Caddy requires the client certificate (the CI test proves that a certificate of another CA fails too).
    - `sudo systemctl start lumio-check-cloudflare.service` ends with no output: the live Cloudflare list matches the Caddyfile.
12. **Console.** `curl -sS -o /dev/null -w '%{http_code}\n' https://api.example.com/platform/auth/get-session` prints 404 with the console on or off: the host of the API does not serve the routes of Lumio staff. Once the console is installed, the same command prints 401 for `https://console.example.com/api/platform/auth/get-session`, 200 for `https://console.example.com/shops` and 404 for `https://console.example.com/assets/gone.js`. Then open `https://api.example.com/docs` and the console in one browser: neither answers 421.

## Launch checklist

Each line is an input only the owner has, or a measurement that only the VM can give. A line that says "done" was done on the VM on 22 December 2026. The others are open.

Inputs:

- Done: the Azure subscription, the region check of first-time step 1, and the VM `lumio` (`Standard_B2als_v2`, x86-64, Ubuntu Server 26.04, zone 1) with its system disk and the data disk `lumio_db`, which the owner made in the portal. The data disk is formatted and mounted (step 3). SSH is open to every address with keys only.
- Done: the storage account with the containers `backups` and `photos`, the role of the VM's identity on `backups`, and the SAS of `photos`, which ends on 22 December 2028.
- Done: the domain on Cloudflare with the proxied `A` record of the API, and the HTTP and HTTPS network rules limited to Cloudflare's ranges (LUM-104).
- Done (LUM-108): steps 4 to 10 with the files of `v0.1.0`. `site.local` of fail2ban is not written, so no address is exempt from a ban. The three database roles sign in with the passwords of `/etc/lumio`. A full backup went to `backups`, and a restore of it into a folder of its own on the VM, with the WAL written after it, came up with the database, the roles and a marker made after the backup. The cluster held no data yet, so this proves the path and not the RTO.
- Open: put the cipher pass of `/etc/pgbackrest/conf.d/site.conf` in the owner's password manager (step 8). Until then a lost VM means lost backups.
- Done (LUM-108): steps 12 and 13, with the owner's approval. `v0.1.0` runs and `https://api.lumiopos.com/health/ready` answers 200 through Cloudflare. The Origin CA certificate ends on 18 December 2041, the origin pull leaf on 21 December 2028. The keys of the origin pull CA and leaf are deleted, so the next leaf comes from a new CA ("Rotating secrets"). The smoke test passed in points 1, 5, 6 (one connection only), 7, 8, 10 and 11, without the event stream.
- **Temporary values in `api.env`, to replace before launch**: `LUMIO_RESEND_API_KEY` (no email goes out, so nobody can finish a sign-up), the two plan prices, and the three bank values, which say `Belum diatur` and `0000000000`. `LUMIO_WEB_ORIGIN` is `https://app.lumiopos.com`, an assumption until the web host is set up, and `LUMIO_MAIL_FROM` is `no-reply@lumiopos.com`. After a change run `systemctl restart lumio-api`.
- Open: Web Analytics of the zone still adds its script to `/docs` (step 12, "Settings"). The policy of the page blocks it, so the page works and the console shows one error.
- Of step 14, the timers of the backup and of `check-cloudflare` run. Open: the timers of `check-backup` and `check-journal`, which need `heartbeats.env`.
- Open (LUM-141): before the release that brings gross profit goes out, `sudo -u postgres psql -X -At --dbname=lumio -c 'select count(*) from sale'` prints 0. If it does not, decide on a backfill of `daily_sales_rollup` and `daily_item_sales_rollup` first.
- The Resend key and a sender domain Resend verified. The Firebase key.
- The plan prices (`LUMIO_PLAN_*`) and the bank details (`LUMIO_BANK_*`).
- The Better Stack account, the monitor and the two heartbeats.
- Open, the console of Lumio staff (LUM-153), in this order:
  1. In Cloudflare a proxied `A` record `console`, and an Origin CA certificate that names `api.lumiopos.com` and `console.lumiopos.com`, installed as in "Rotating secrets".
  2. After the release that brings `/etc/caddy/sites` (LUM-173): install the new Caddyfile, make that folder and reload Caddy.
  3. The timer of `check-journal` from the line on step 14 above. Without it nobody hears of a locked staff account. Then see that an alert arrives by mail: `systemd-run --unit=alert-test false` leaves a failed unit that the next check reports, and `systemctl reset-failed alert-test` clears it (not tried).
  4. The three settings of the console in `api.env`, `LUMIO_CONSOLE_ORIGIN` in `operator.env`, the key in the password manager, and `systemctl restart lumio-api`.
  5. The console itself: copy `lumio-console-X.Y.Z.tar.gz` and its `.sha256` from the GitHub Release of `lumio-console` to `/root` and install them as its `CLAUDE.md`, "Releases", says. The script checks the site file with the whole Caddyfile, puts it in `/etc/caddy/sites` and reloads Caddy. Then run point 12 of the smoke test. Go on only when `https://console.lumiopos.com/setup` loads.
  6. `owner-link` for yourself ("lumio-admin") and the set-up. Then invite a second Owner, so that a lost phone never needs the server. The invitation needs the Resend key above.
  7. A monitor in Better Stack for the console.
  8. Before launch, the legal view on keeping the log of staff actions for 3 years.
  9. Before the release with the sign-in by email code (LUM-361): the quota of emails a day and a month at Resend. The codes count towards it together with the emails of the shops, at most 30 a day for each member of staff, and a quota that is used up stops the sign-up codes too.
- Done: the identity, the role, the two repository settings and the three repository variables of first-time step 16, which the deploy workflow needs.

Measurements on the VM, each recorded in `docs/stack.md`:

- Memory: resident size of the API, PostgreSQL, Caddy and pgBackRest under load against the rows of "Memory budget on the VM", and whether `MemoryMax=768M` fits. Free memory and the page cache left, with no swap. Also record `systemctl show lumio-api -p MemoryPeak`.
- Disk: done, `pg_test_fsync -s 3` on the data disk (stack layer 15 has the numbers). Open: the load tests below on the data disk, and whether the 120 IOPS of the system disk, which carries the journal and the PostgreSQL log, are enough once its burst of 3,500 is spent.
- Argon2id timing under sustained load (team item 9).
- Load tests (`examples/push_backlog` starts its own PostgreSQL container, so it cannot use the production database): on a test VM of the same size with Docker, never on the production VM. Run it with banked CPU credits and with them drained, and record both. Include the worst-batch probe. The example has to share the two vCPUs with what it measures, so its times there are an upper bound. After a stopped run check that no container, volume or `lumio-api` process is left (LUM-61). Check `sum(sales_count) = count(sale)` and that the totals match after two tills of one outlet push together (LUM-65).
- Reports: `listDayCloseReports` over 93 days and `getDayCloseReport` at about 2,000 sales a day, with the wall time and the time the pool connection is held (one of 6). If it is slow, one query per page (LUM-64).
- Export: the CSV export stream with Caddy and Cloudflare in front (no send timeout is set, LUM-65, and Cloudflare ends an answer that has not started after 125 seconds). Refund branch of the export at tens of thousands of refunds (LUM-73). When production holds data, build new `sale` indexes with `create index concurrently` outside a transaction (LUM-73).
- Fair ingest places (LUM-89): 15 tills pushing their backlogs together, the share of answers that are 429, and the wait of 5 s when the batch time nears it, which sets the read timeout of at least 30 s that the clients need (`contract/sync.md`, "Fair ingest places").
- Movement budget (LUM-61): the lone largest sale the contract allows, and a batch of 20,000 stock movements, with the CPU credits used up (`contract/sync.md`, "Movement budget").
- Push: p95 of a push with the NOTIFY commit lock, and the RefreshAll burst of 50 streams against pushes on the pool of 6 (LUM-66). Check that Caddy does not buffer or cut `/owner-dashboard/events`, and that a restart ends the streams at once.
- Billing: `sync_invoice` for a tenant with years of paid invoices (LUM-75).
- Tenant deletion (LUM-71): time `identity_delete_tenant` once for a loaded tenant. Photo files are deleted one request at a time, so time that for a tenant with many photos too.
- The restore drill of "Restore drill", with its measured time as the RTO.
- Backup: `pgbackrest` resident memory during a backup, and the alert at 256 MiB of WAL waiting in `pg_wal` (the `.ready` files, counted by `check-backup`), against a real outage of the container: it must fire well before the 2 GiB at which pgBackRest drops WAL and still reports success. Also the time one WAL segment takes to archive.
- A rotation of each secret in "Rotating secrets", once.
