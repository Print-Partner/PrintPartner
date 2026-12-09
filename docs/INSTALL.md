# Install Print Partner

This guide installs the self-hosted Docker setup on macOS, Windows, or Linux. The container runs `pp-server`, which serves the web app and API on port 8080. The SQLite data and synced files stay in a Docker volume. [Docker image](docker.md) describes the image in detail.

## Requirements

- Docker Engine with Compose v2, or Docker Desktop
- A browser
- Git, unless you download the repository as a zip file

Verify Docker before continuing:

```bash
docker --version
docker compose version
```

Both commands must succeed. Install Docker from the [official Docker documentation](https://docs.docker.com/get-docker/) if either command is missing.

## Download Print Partner

```bash
git clone https://github.com/Print-Partner/PrintPartner.git
cd PrintPartner
```

If you do not use Git, download the source archive from the [Print Partner repository](https://github.com/Print-Partner/PrintPartner), extract it, and open that directory in a terminal.

## Start the container

Pull the published image and run it in the background:

```bash
docker compose pull
docker compose up -d
```

If the pull is denied, build the image from source instead:

```bash
docker compose up --build -d
```

Check the service:

```bash
docker compose ps
docker compose logs -f print-partner
```

The container runs as uid 1000 with a read-only root filesystem, a 1 GB `/tmp` tmpfs, and no Linux capabilities. Compose publishes port 8080 on this computer's loopback address only.

## Sign in

The first browser gets in through a single-use sign-in link. Ask the running server for one:

```bash
docker compose exec print-partner pp-server bootstrap-url --data /data
```

Open the printed `http://127.0.0.1:8080/__desktop/bootstrap?token=...` link within 60 seconds. On first run it opens the setup screen, where you create the owner account. Later visits use that account. Run the command again for a new link. [Sign in](docker.md#sign-in) has the details.

## Open it from another computer

Set `PP_BIND_ADDRESS` to this computer's LAN IP address, for example in `.env`:

```bash
echo 'PP_BIND_ADDRESS=192.168.1.20' >> .env
docker compose up -d
```

Open `http://192.168.1.20:8080` from another device on the same network. The server accepts literal IP addresses only, not host names. Get a sign-in link as above and replace its host with that address. Allow inbound TCP port 8080 through the host firewall if needed.

The server speaks plain HTTP. Do not expose it to the public internet. MCP clients need an API key; see [Connect an MCP client](docker.md#connect-an-mcp-client).

## Create the first build

1. Open **Library** and add a GitHub repository, local folder, or zip file.
2. Sync the source and confirm its import rules.
3. Select **New Build** and enter a name.
4. Attach the source and select STL files on **Sources**.
5. Review quantities and warnings on **Plan**, then apply the draft.
6. Track printed units on **Checkoff**.
7. Arrange plates and export or send files from **Production**.

## Data storage

The Compose file mounts the `pp-data` volume at `/data`. It holds the SQLite database, synced source repositories, generated thumbnails, and exports. [Volumes and the data directory](docker.md#volumes-and-the-data-directory) lists every file.

Stopping the container does not delete the volume:

```bash
docker compose down
```

Never add `-v` unless you intend to delete the named volume. Compose prefixes named volumes with the project name, so the host volume is usually `<project>_pp-data`. `docker volume ls` lists it.

## Run with a host directory

The named volume is the simplest option. To use a host bind mount, create the directory and give uid 1000 access:

```bash
sudo mkdir -p /srv/print-partner
sudo chown 1000:1000 /srv/print-partner
sudo chmod 0700 /srv/print-partner
```

Replace the service volume in `docker-compose.yml`:

```yaml
services:
  print-partner:
    volumes:
      - /srv/print-partner:/data
```

The image never starts as root and never changes the owner of `/data`. To run under another uid, see [Volume ownership](docker.md#volume-ownership).

## Update

```bash
git pull --ff-only
docker compose pull
docker compose up -d
```

If you build locally, replace `docker compose pull` with `docker compose build --pull`.

## Upgrade from the Node image

Releases up to 3.3.0 ran a Node image, and its data is in the `print-partner-data` volume. The Rust image does not open that volume: it starts on its own `pp-data` volume, and the Node volume is never changed. Import the Node data into `pp-data` once, before the first start of the new image:

1. Stop the old container: `docker compose down`. Do not add `-v`.
2. Find the Node volume's name with `docker volume ls`. It is usually `<project>_print-partner-data`. Do not create `pp-data` yourself: the next `docker compose run` creates `<project>_pp-data` empty. If `pp-data` already exists from an earlier start of the new image, see the note after these steps.
3. Pull or build the new image: `docker compose pull`, or `docker compose build`.
4. Dry-run the import, then run it. The Node volume is mounted read-only:

   ```bash
   docker compose run --rm --no-deps -T \
     -v <project>_print-partner-data:/node:ro \
     print-partner pp-server import --from /node --dry-run
   docker compose run --rm --no-deps -T \
     -v <project>_print-partner-data:/node:ro \
     print-partner pp-server import --from /node --data /data
   ```

5. Read the last line. It should say `destination: an imported installation, ready to start with --data`. Then start the new image: `docker compose up -d`.

If the new image already started on an empty `pp-data` and you created an account there, the import refuses that volume. Stop the container, remove only that new volume with `docker volume rm <project>_pp-data`, and import again. Keep `print-partner-data` until you have checked your Builds in the new install. [Node import](node-import.md) explains the report, refusals, and what each record becomes.

## Change the port

Edit the port mapping in `docker-compose.yml`. This example publishes the app on port 9090:

```yaml
ports:
  - "${PP_BIND_ADDRESS:-127.0.0.1}:9090:8080"
```

Restart the container, open `http://127.0.0.1:9090`, and replace the port in sign-in links.

## Troubleshooting

### Port 8080 is already in use

Change the host-side port as shown above, or stop the process that owns port 8080.

### The server refuses to start on `/data`

`docker compose logs print-partner` gives the reason. A non-empty directory without the ownership marker, such as a Node data folder, is refused and left unchanged; import it as in [Upgrade from the Node image](#upgrade-from-the-node-image). A bind mount must be owned by uid 1000:

```bash
sudo chown -R 1000:1000 /srv/print-partner
docker compose up -d
```

### Another device cannot connect

Confirm that `PP_BIND_ADDRESS` is this computer's LAN IP address, open the page by that IP address rather than a host name, and allow inbound TCP 8080 through the host firewall.

### Windows Docker does not start

Docker Desktop uses WSL 2. Confirm that WSL 2 is enabled and Docker Desktop integration is active for your Linux distribution.

## Next steps

- [Documentation index](README.md)
- [Docker image](docker.md)
- [Operations](../OPERATIONS.md)
- [MCP setup](assistant-mcp.md)
- [Printer setup](integrations/PRINTER_SETUP.md)
