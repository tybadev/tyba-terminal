// O build do release recusa .deb/.rpm com nome que o auto-update não assina.
// Pastas sintéticas: o script só olha o nome dos arquivos.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { packageName } from "./update-manifest.mjs";

const SCRIPT = join(import.meta.dir, "check-package-names.sh");
const VERSION = "2.2.0";
const DEB = "Tyba_2.2.0_amd64.deb";
const RPM = "Tyba-2.2.0-1.x86_64.rpm";

let tmp: string;
let n = 0;

beforeAll(() => {
  tmp = mkdtempSync(join(tmpdir(), "tyba-pkg-names-"));
});
afterAll(() => {
  rmSync(tmp, { recursive: true, force: true });
});

/** Monta um bundle/ com esses arquivos em deb/ e rpm/ e roda o script. */
function run(debs: string[], rpms: string[], version = VERSION) {
  const bundle = join(tmp, `b${n++}`);
  for (const [dir, names] of [["deb", debs], ["rpm", rpms]] as const) {
    mkdirSync(join(bundle, dir), { recursive: true });
    for (const name of names) writeFileSync(join(bundle, dir, name), "");
  }
  return spawnSync("bash", [SCRIPT, bundle, version], { encoding: "utf8" });
}

describe("check-package-names.sh", () => {
  test("os nomes do teste são os do verificador", () => {
    expect(packageName("linux-x86_64-deb", VERSION)).toBe(DEB);
    expect(packageName("linux-x86_64-rpm", VERSION)).toBe(RPM);
  });

  test("nomes certos passam", () => {
    const r = run([DEB], [RPM]);
    expect(r.stdout).toBe(`ok: ${DEB}\nok: ${RPM}\n`);
    expect(r.status).toBe(0);
  });

  test("pasta que o bundler deixa ao lado do pacote não conta", () => {
    const bundle = join(tmp, "com-pasta");
    mkdirSync(join(bundle, "deb", "Tyba_2.2.0_amd64", "data"), { recursive: true });
    writeFileSync(join(bundle, "deb", "Tyba_2.2.0_amd64", "data", "outro.deb"), "");
    writeFileSync(join(bundle, "deb", DEB), "");
    mkdirSync(join(bundle, "rpm"));
    writeFileSync(join(bundle, "rpm", RPM), "");
    const r = spawnSync("bash", [SCRIPT, bundle, VERSION], { encoding: "utf8" });
    expect(r.status).toBe(0);
  });

  const bad: [string, string[], string[], string][] = [
    [".rpm com release -2", [DEB], ["Tyba-2.2.0-2.x86_64.rpm"], "o .rpm saiu como Tyba-2.2.0-2.x86_64.rpm"],
    [".rpm aarch64", [DEB], ["Tyba-2.2.0-1.aarch64.rpm"], "o .rpm saiu como Tyba-2.2.0-1.aarch64.rpm"],
    [".rpm de outra versão", [DEB], ["Tyba-2.1.9-1.x86_64.rpm"], "o .rpm saiu como Tyba-2.1.9-1.x86_64.rpm"],
    [".deb de outra versão", ["Tyba_2.1.9_amd64.deb"], [RPM], "o .deb saiu como Tyba_2.1.9_amd64.deb"],
    [".deb em minúscula", ["tyba_2.2.0_amd64.deb"], [RPM], "o .deb saiu como tyba_2.2.0_amd64.deb"],
    ["dois .deb", [DEB, "Tyba_2.2.0_arm64.deb"], [RPM], "mais de um .deb"],
    ["dois .rpm", [DEB], [RPM, "Tyba-2.2.0-2.x86_64.rpm"], "mais de um .rpm"],
    ["nenhum .rpm", [DEB], [], "nenhum .rpm"],
    ["nenhum .deb", [], [RPM], "nenhum .deb"],
  ];
  for (const [what, debs, rpms, message] of bad) {
    test(`recusa: ${what}`, () => {
      const r = run(debs, rpms);
      expect(r.status).toBe(1);
      expect(r.stdout).toContain(`::error::${message}`);
    });
  }

  test("a versão é a pedida, não a do arquivo", () => {
    const r = run([DEB], [RPM], "2.2.1");
    expect(r.status).toBe(1);
    expect(r.stdout).toContain("o auto-update só assina Tyba_2.2.1_amd64.deb");
  });

  test("versão fora do formato e pasta ausente falham", () => {
    const r = run([DEB], [RPM], "dry-v2.2.0");
    expect(r.status).toBe(1);
    expect(r.stdout).toContain("::error::o verificador não soube dizer o nome");

    const semPasta = spawnSync("bash", [SCRIPT, join(tmp, "nao-existe"), VERSION], { encoding: "utf8" });
    expect(semPasta.status).toBe(1);
    expect(semPasta.stdout).toContain("::error::não há a pasta");

    expect(spawnSync("bash", [SCRIPT], { encoding: "utf8" }).status).not.toBe(0);
  });
});
