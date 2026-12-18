// Testes do latest.json com uma chave DESCARTÁVEL: gerada pelo próprio teste
// num diretório temporário e apagada no fim. A chave de update de verdade
// nunca passa por aqui (nem pelo CI).
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  MISSING_KEY_MSG,
  buildManifest,
  checkManifest,
  compareTags,
  confPubkeyOf,
  decodeBase64Strict,
  gateApplies,
  keyContinuityErrors,
  previousTag,
} from "./update-manifest.mjs";

const ROOT = join(import.meta.dir, "..");
const TAURI = join(ROOT, "node_modules", ".bin", "tauri");
const SCRIPT = join(import.meta.dir, "update-manifest.mjs");
const SIGN_RELEASE = join(import.meta.dir, "sign-release.sh");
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

// Mesmo caminho do sign-release.sh: o CONTEÚDO da chave vai pelo env (lá,
// vindo do `op read`), nunca um caminho de arquivo.
function sign(key: string, file: string) {
  const env: Record<string, string | undefined> = {
    ...process.env,
    TAURI_SIGNING_PRIVATE_KEY: readFileSync(key, "utf8"),
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "",
  };
  delete env.TAURI_SIGNING_PRIVATE_KEY_PATH;
  const r = spawnSync(TAURI, ["signer", "sign", file], { encoding: "utf8", env });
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

  test("base64 frouxo na assinatura ou na chave falha", () => {
    for (const bad of [`${sig(APP)}\n`, ` ${sig(APP)}`, sig(APP).replace(/=+$/, ""), sig(APP).replace(/\+/g, "-")]) {
      if (bad === sig(APP)) continue;
      const m = manifest();
      m.platforms["linux-x86_64"].signature = bad;
      expect(check(m).join("\n")).toContain("base64 inválido");
    }
    expect(check(manifest(), { pubB64: `${pub()}!` }).join("\n")).toContain("base64 inválido");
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
});

test("base64 estrito: alfabeto, padding e ida e volta", () => {
  expect(decodeBase64Strict("QQ==", "x").toString()).toBe("A");
  expect(decodeBase64Strict("", "x").length).toBe(0);
  for (const bad of ["QQ", "QQ=", "QR==", "Q Q==", "QQ==\n", "-_==", "QQ===", "Q===", "QUJD\nREVG"]) {
    expect(() => decodeBase64Strict(bad, "x")).toThrow("base64 inválido");
  }
});

test("tag fora do formato falha fechado, nunca vira \"não se aplica\"", () => {
  for (const bad of ["dry-v2.2.0", "v2.2", "2.2.0", "v2.2.0 ", "v2.2.0-", "", "v2.2.0/x"]) {
    expect(() => gateApplies(bad)).toThrow("fora do formato");
  }
  const ok = cli("applies", "--tag", "v2.1.2");
  expect(ok.status).toBe(0);
  expect(ok.stdout.trim()).toBe("não");
  expect(cli("applies", "--tag", "v2.2.0").stdout.trim()).toBe("sim");
  const bad = cli("applies", "--tag", "dry-v2.2.0");
  expect(bad.status).not.toBe(0);
  expect(bad.stdout).toBe("");
});

test("release anterior pela ordem de versão", () => {
  expect(compareTags("v2.2.0-beta.1", "v2.2.0")).toBeLessThan(0);
  expect(compareTags("v2.10.0", "v2.9.9")).toBeGreaterThan(0);
  const tags = ["v2.1.2", "v2.2.0", "v2.0.0", "v2.2.0-beta.1", "lixo", "v2.10.0"];
  expect(previousTag(tags, "v2.2.1")).toBe("v2.2.0");
  expect(previousTag(tags, "v2.2.0")).toBe("v2.2.0-beta.1");
  expect(previousTag(tags, "v2.0.0")).toBeUndefined();
  expect(() => previousTag(tags, "dry-v2.2.1")).toThrow();
});

describe("continuidade da chave pública", () => {
  const K1 = "a2V5LTE=";
  const K2 = "a2V5LTI=";
  test("primeiro release com chave e chave igual à anterior passam", () => {
    expect(keyContinuityErrors({ pub: K1, allowRotation: false })).toEqual([]);
    expect(keyContinuityErrors({ pub: K1, prevPub: `${K1}\n`, allowRotation: false })).toEqual([]);
    expect(keyContinuityErrors({ pub: K1, confPubkey: K1, prevPub: K1, allowRotation: false })).toEqual([]);
  });
  test("tauri.conf.json com outra chave falha; sem o campo, pula", () => {
    expect(keyContinuityErrors({ pub: K1, confPubkey: K2, allowRotation: true }).join()).toContain("tauri.conf.json");
    expect(confPubkeyOf({ plugins: { updater: { pubkey: K1 } } })).toBe(K1);
    expect(confPubkeyOf({ plugins: {} })).toBeUndefined();
  });
  test("troca de chave sem rotação explícita falha", () => {
    expect(keyContinuityErrors({ pub: K2, prevPub: K1, allowRotation: false }).join()).toContain("--rotate-key");
    expect(keyContinuityErrors({ pub: K2, prevPub: K1, rotatedFrom: K1, allowRotation: false }).length).toBe(1);
  });
  test("rotação exige o marcador com a chave anterior", () => {
    expect(keyContinuityErrors({ pub: K2, prevPub: K1, allowRotation: true }).join()).toContain("marcador");
    expect(keyContinuityErrors({ pub: K2, prevPub: K1, rotatedFrom: K2, allowRotation: true }).length).toBe(1);
    expect(keyContinuityErrors({ pub: K2, prevPub: K1, rotatedFrom: `${K1}\n`, allowRotation: true })).toEqual([]);
  });
});

describe("chave do app (F2)", () => {
  const PUB = join(ROOT, "src-tauri", "update-key.pub");
  const CONF = join(ROOT, "src-tauri", "tauri.conf.json");
  test("plugins.updater.pubkey é a de update-key.pub; sem ela, vazia (o app só avisa)", () => {
    const conf = confPubkeyOf(JSON.parse(readFileSync(CONF, "utf8")));
    if (!existsSync(PUB)) {
      // Nunca uma chave de mentira: vazia, o core não liga o updater.
      expect(conf).toBe("");
      return;
    }
    const r = spawnSync(
      "node",
      [SCRIPT, "keycheck", "--pubkey", PUB, "--conf", CONF, "--allow-rotation", "0"],
      { encoding: "utf8" },
    );
    expect(r.stderr).toBe("");
    expect(r.status).toBe(0);
  });
});

describe("sign-release.sh recusa antes de tocar rede, chave ou senha", () => {
  // Env limpo de agente: o teste pode estar rodando dentro de um.
  const cleanEnv = () => {
    const env: Record<string, string | undefined> = { ...process.env };
    for (const k of Object.keys(env)) {
      if (/^(CLAUDECODE|CLAUDE_CODE_ENTRYPOINT|TYBA_PANE)$/.test(k) || /^CODEX_/.test(k)) delete env[k];
    }
    return env;
  };
  const run = (env: Record<string, string | undefined>, ...args: string[]) =>
    spawnSync("bash", [SIGN_RELEASE, ...args], { encoding: "utf8", env, stdin: "ignore" });

  test("dentro de agente ou pane do TYBA", () => {
    for (const v of ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "TYBA_PANE", "CODEX_SANDBOX"]) {
      const r = run({ ...cleanEnv(), [v]: "1" }, "v2.2.0");
      expect(r.status).toBe(1);
      expect(r.stderr).toContain("fora do TYBA");
    }
  });

  test("tag fora do formato", () => {
    for (const bad of ["2.2.0", "dry-v2.2.0", "v2.2"]) {
      const r = run(cleanEnv(), bad);
      expect(r.status).toBe(1);
      expect(r.stderr).toContain("uso:");
    }
  });
});
