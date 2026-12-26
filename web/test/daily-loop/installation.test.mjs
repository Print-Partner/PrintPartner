import assert from "node:assert/strict";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  cleanupCommands,
  imageArgs,
  importerRunArgs,
  leftoverLists,
  productRunArgs,
  runNames,
  treeDigest,
} from "./installation.mjs";

const RUN = "pp-daily-loop-0a1b2c3d";

test("a local run builds the working tree and a CI run tags the exact image for HEAD", () => {
  const commit = "a".repeat(40);
  const image = runNames(RUN).image;
  assert.deepEqual(imageArgs({ commit, image, env: { PP_DAILY_LOOP_CI_IMAGE: "ignored locally" } }), [
    "build", "-f", "Dockerfile.rust", "--build-arg", `PP_COMMIT=${commit}`, "-t", image, ".",
  ]);
  const ciImage = `sha256:${"b".repeat(64)}`;
  const inspect = (id, format) => {
    assert.equal(id, ciImage);
    assert.equal(format, '{{index .Config.Labels "org.opencontainers.image.revision"}}');
    return commit;
  };
  const env = { GITHUB_ACTIONS: "true", PP_DAILY_LOOP_CI_IMAGE: ciImage };
  assert.deepEqual(imageArgs({ commit, image, env, inspect }), ["tag", ciImage, image]);
});

test("a missing image ID, mutable tag or wrong revision stops CI before the containers start", () => {
  const options = { commit: "a".repeat(40), image: runNames(RUN).image };
  const env = { GITHUB_ACTIONS: "true" };
  assert.throws(() => imageArgs({ ...options, env }), /full image ID/);
  for (const ciImage of ["", "pp-server:ci", "sha256:123", "--help"]) {
    assert.throws(() => imageArgs({ ...options, env: { ...env, PP_DAILY_LOOP_CI_IMAGE: ciImage } }), /full image ID/);
  }
  env.PP_DAILY_LOOP_CI_IMAGE = `sha256:${"b".repeat(64)}`;
  for (const revision of ["", "c".repeat(40)]) {
    assert.throws(() => imageArgs({ ...options, env, inspect: () => revision }), /Expected image revision/);
  }
});

test("every container, volume, network and tag of a run carries the run's name", () => {
  const names = runNames(RUN);
  assert.deepEqual(names, {
    container: RUN,
    simulator: `${RUN}-sim`,
    spoolman: `${RUN}-spoolman`,
    importer: `${RUN}-import`,
    network: RUN,
    volume: RUN,
    importVolume: `${RUN}-imported`,
    restore: `${RUN}-restore`,
    restoreVolume: `${RUN}-restored`,
    image: `${RUN}:test`,
  });
  // The leftover lists filter on the run's name, so each one must contain it.
  for (const value of Object.values(names)) assert.ok(value.startsWith(RUN), value);
  const volumes = [names.volume, names.importVolume, names.restoreVolume];
  assert.equal(new Set(volumes).size, 3, "three different volumes");
  assert.equal(new Set([names.container, names.importer, names.restore, names.simulator, names.spoolman]).size, 5);
});

test("the cleanup removes every container, the three volumes, the network and the image tag", () => {
  const names = runNames(RUN);
  assert.deepEqual(cleanupCommands(names), [
    ["rm", "-f", RUN, `${RUN}-import`, `${RUN}-restore`, `${RUN}-sim`, `${RUN}-spoolman`],
    ["network", "rm", RUN],
    ["volume", "rm", "-f", RUN, `${RUN}-imported`, `${RUN}-restored`],
    ["rmi", `${RUN}:test`],
  ]);
  assert.deepEqual(leftoverLists(RUN), [
    ["ps", "-aq", "--filter", `name=${RUN}`],
    ["volume", "ls", "-q", "--filter", `name=${RUN}`],
    ["network", "ls", "-q", "--filter", `name=${RUN}`],
    ["images", "-q", "--filter", `reference=${RUN}`],
  ]);
});

test("the product container runs as docs/docker.md says, on the volume it is given", () => {
  const names = runNames(RUN);
  const args = productRunArgs({ ...names, volume: names.importVolume });
  assert.deepEqual(args.slice(0, 5), ["run", "-d", "--name", RUN, "--network"]);
  assert.equal(args[args.indexOf("--network") + 1], RUN);
  assert.equal(args[args.indexOf("-p") + 1], "127.0.0.1::8080");
  assert.equal(args[args.indexOf("-v") + 1], `${RUN}-imported:/data`);
  for (const flag of ["--read-only", "no-new-privileges", "ALL"]) assert.ok(args.includes(flag), flag);
  assert.equal(args.at(-1), `${RUN}:test`);
});

test("the restore container runs as the product container does, on loopback only, on its own volume", () => {
  const names = runNames(RUN);
  const args = productRunArgs({ ...names, container: names.restore, volume: names.restoreVolume });
  assert.equal(args[args.indexOf("--name") + 1], `${RUN}-restore`);
  assert.equal(args[args.indexOf("-v") + 1], `${RUN}-restored:/data`);
  // Every published port is bound to host loopback.
  const published = args.flatMap((arg, at) => (args[at - 1] === "-p" ? [arg] : []));
  assert.deepEqual(published, ["127.0.0.1::8080"]);
});

test("the importer reads the Node installation read-only at its own path and writes the new volume at /data", () => {
  const names = runNames(RUN);
  const args = importerRunArgs({
    container: names.importer,
    volume: names.importVolume,
    image: names.image,
    nodeDir: "/tmp/run-node/node",
  });
  assert.deepEqual(args.slice(0, 6), ["run", "--rm", "--name", `${RUN}-import`, "--network", "none"]);
  const mounts = args.flatMap((arg, at) => (args[at - 1] === "-v" ? [arg] : []));
  assert.deepEqual(mounts, ["/tmp/run-node/node:/tmp/run-node/node:ro", `${RUN}-imported:/data`]);
  assert.ok(!args.includes("-p"), "the importer publishes no port");
  assert.deepEqual(args.slice(args.indexOf(`${RUN}:test`)), [
    `${RUN}:test`,
    ...["pp-server", "import", "--from", "/tmp/run-node/node", "--data", "/data"],
  ]);
});

test("the tree digest changes with any byte, name, mode or time under the folder, and only then", () => {
  const dir = mkdtempSync(join(tmpdir(), "pp-daily-loop-digest-"));
  try {
    mkdirSync(join(dir, "repos/s01"), { recursive: true });
    writeFileSync(join(dir, "print-partner.db"), "rows");
    writeFileSync(join(dir, "repos/s01/part.stl"), "solid part\n");
    const first = treeDigest(dir);
    assert.equal(treeDigest(dir), first, "reading the folder changes nothing");

    const changes = [
      () => writeFileSync(join(dir, "repos/s01/part.stl"), "solid PART\n"),
      () => utimesSync(join(dir, "print-partner.db"), 1, 1),
      () => chmodSync(join(dir, "print-partner.db"), 0o604),
      () => writeFileSync(join(dir, "print-partner.db-shm"), ""),
    ];
    let previous = first;
    for (const change of changes) {
      change();
      const next = treeDigest(dir);
      assert.notEqual(next, previous, change.toString());
      previous = next;
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
