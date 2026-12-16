// Testes do latest.json com uma chave DESCARTÁVEL: gerada pelo próprio teste
// num diretório temporário e apagada no fim. A chave de update de verdade
// nunca passa por aqui (nem pelo CI).
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  MISSING_KEY_MSG,
  buildManifest,
  checkManifest,
  gateApplies,
} from "./update-manifest.mjs";

const ROOT = join(import.meta.dir, "..");
const TAURI = join(ROOT, "node_modules", ".bin", "tauri");
const SCRIPT = join(import.meta.dir, "update-manifest.mjs");
const TAG = "v2.2.0";
const APP = "Tyba_2.2.0_amd64.AppImage";
const EXE = "Tyba_2.2.0_x64-setup.exe";

let tmp: string;

function genKey(dir: string) {
  mkdirSync(dir, { recursive: true });
  const r = spawnSync(TAURI, ["signer", "generate", "--ci", "-p", "", "-w", join(dir, "k.key")], {
    encoding: "utf8",
  });
  if (r.status !== 0) throw new Error(r.stderr || r.stdout);
  return join(dir, "k.key");
}

function sign(key: string, file: string) {
  const r = spawnSync(TAURI, ["signer", "sign", "-f", key, file], {
    encoding: "utf8",
    env: { ...process.env, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "" },
  });
  if (r.status !== 0) throw new Error(r.stderr || r.stdout);
}

function cli(...args: string[]) {
  return spawnSync("bun", [SCRIPT, ...args], { encoding: "utf8" });
}

const read = (name: string) => readFileSync(join(tmp, "rel", name));
const pub = () => readFileSync(join(tmp, "key", "k.key.pub"), "utf8");
const sig = (name: string) => readFileSync(join(tmp, "rel", `${name}.sig`), "utf8");
const manifest = () => JSON.parse(readFileSync(join(tmp, "rel", "latest.json"), "utf8"));
const check = (m: unknown, extra: Partial<Parameters<typeof checkManifest>[1]> = {}) =>
  checkManifest(m, { tag: TAG, pubB64: pub(), assetNames: [APP, EXE], readAsset: read, ...extra });

beforeAll(() => {
  tmp = mkdtempSync(join(tmpdir(), "tyba-update-test-"));
  const key = genKey(join(tmp, "key"));
  mkdirSync(join(tmp, "rel"));
  for (const name of [APP, EXE]) {
    writeFileSync(join(tmp, "rel", name), `conteúdo falso de ${name}\n`);
    sign(key, join(tmp, "rel", name));
  }
  // Mesmo caminho do sign-release.sh: o CLI monta e já confere.
  const r = cli(
    "build", "--tag", TAG, "--dir", join(tmp, "rel"), "--pubkey", join(tmp, "key", "k.key.pub"),
    "--asset", `linux-x86_64=${APP}`, "--asset", `windows-x86_64=${EXE}`,
  );
  if (r.status !== 0) throw new Error(r.stderr);
}, 60_000);

afterAll(() => {
  rmSync(tmp, { recursive: true, force: true });
});

describe("latest.json", () => {
  test("válido passa, com as URLs finais do release", () => {
    const m = manifest();
    expect(m.version).toBe("2.2.0");
    expect(m.platforms["linux-x86_64"].url).toBe(
      `https://github.com/tybadev/tyba-terminal/releases/download/${TAG}/${APP}`,
    );
    expect(m.platforms["windows-x86_64"].signature).toBe(sig(EXE));
    expect(check(m)).toEqual([]);
    const r = cli("verify", "--tag", TAG, "--dir", join(tmp, "rel"), "--pubkey", join(tmp, "key", "k.key.pub"));
    expect(r.status).toBe(0);
  });

  test("arquivo adulterado falha", () => {
    const errs = check(manifest(), {
      readAsset: (n: string) => (n === APP ? Buffer.from("trocado\n") : read(n)),
    });
    expect(errs.join("\n")).toContain("não confere com o arquivo");
  });

  test("assinatura de outra chave falha", () => {
    const other = genKey(join(tmp, "other"));
    copyFileSync(join(tmp, "rel", APP), join(tmp, "other", APP));
    sign(other, join(tmp, "other", APP));
    const m = manifest();
    m.platforms["linux-x86_64"].signature = readFileSync(join(tmp, "other", `${APP}.sig`), "utf8");
    expect(check(m).join("\n")).toContain("outra chave");
    // E a chave pública trocada recusa o manifesto inteiro.
    const errs = check(manifest(), { pubB64: readFileSync(join(tmp, "other", "k.key.pub"), "utf8") });
    expect(errs.length).toBe(2);
  });

  test("assinatura de um asset usada em outro falha", () => {
    const m = manifest();
    m.platforms["linux-x86_64"].signature = sig(EXE);
    expect(check(m).join("\n")).toContain("linux-x86_64");
  });

  test("version diferente da tag falha", () => {
    expect(check({ ...manifest(), version: "2.1.9" }).join("\n")).toContain("não bate com a tag");
    expect(check(manifest(), { tag: "v2.2.1" }).length).toBeGreaterThan(0);
  });

  test("URL fora do release falha", () => {
    for (const url of [
      `https://github.com/tybadev/tyba-terminal/releases/download/v2.1.2/${APP}`,
      `https://evil.example/${APP}`,
      `https://github.com/tybadev/tyba-terminal/releases/download/${TAG}/../v2.1.2/${APP}`,
    ]) {
      const m = manifest();
      m.platforms["linux-x86_64"].url = url;
      expect(check(m).length).toBeGreaterThan(0);
    }
    // Asset que não está no release.
    expect(check(manifest(), { assetNames: [EXE] }).join("\n")).toContain("não é asset");
  });

  test("plataforma obrigatória ausente falha", () => {
    const m = manifest();
    delete m.platforms["windows-x86_64"];
    expect(check(m).join("\n")).toContain("windows-x86_64 ausente");
  });

  test("latest.json ausente e chave pública ausente falham fechado", () => {
    const dir = join(tmp, "vazio");
    mkdirSync(dir);
    const noJson = cli("verify", "--tag", TAG, "--dir", dir, "--pubkey", join(tmp, "key", "k.key.pub"));
    expect(noJson.status).toBe(1);
    expect(noJson.stderr).toContain("latest.json ausente");
    const noKey = cli("verify", "--tag", TAG, "--dir", join(tmp, "rel"), "--pubkey", join(dir, "nada.pub"));
    expect(noKey.status).toBe(1);
    expect(noKey.stderr).toContain(MISSING_KEY_MSG);
  });

  test("buildManifest recusa nome de asset com caminho", () => {
    expect(() =>
      buildManifest({ tag: TAG, pubDate: "x", assets: [{ platform: "p", name: "../x", signature: "s" }] }),
    ).toThrow();
  });
});

test("a trava vale só a partir da 2.2.0", () => {
  expect(gateApplies("v2.2.0")).toBe(true);
  expect(gateApplies("v2.2.0-beta.1")).toBe(true);
  expect(gateApplies("v2.10.0")).toBe(true);
  expect(gateApplies("v3.0.0")).toBe(true);
  expect(gateApplies("v2.1.2")).toBe(false);
  expect(gateApplies("v1.9.9")).toBe(false);
  expect(gateApplies("dry-v2.2.0")).toBe(false);
});
