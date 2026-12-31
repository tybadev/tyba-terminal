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
  packageName,
  previousTag,
} from "./update-manifest.mjs";

const ROOT = join(import.meta.dir, "..");
const TAURI = join(ROOT, "node_modules", ".bin", "tauri");
const SCRIPT = join(import.meta.dir, "update-manifest.mjs");
const SIGN_RELEASE = join(import.meta.dir, "sign-release.sh");
const TAG = "v2.2.0";
const APP = "Tyba_2.2.0_amd64.AppImage";
const EXE = "Tyba_2.2.0_x64-setup.exe";
const DEB = "Tyba_2.2.0_amd64.deb";
const RPM = "Tyba-2.2.0-1.x86_64.rpm";
const ALL = [APP, EXE, DEB, RPM];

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
  checkManifest(m, { tag: TAG, pubB64: pub(), assetNames: ALL, readAsset: read, ...extra });

beforeAll(() => {
  tmp = mkdtempSync(join(tmpdir(), "tyba-update-test-"));
  const key = genKey(join(tmp, "key"));
  mkdirSync(join(tmp, "rel"));
  for (const name of ALL) {
    writeFileSync(join(tmp, "rel", name), `conteúdo falso de ${name}\n`);
    sign(key, join(tmp, "rel", name));
  }
  // Mesmo caminho do sign-release.sh: o CLI monta e já confere.
  const r = cli(
    "build", "--tag", TAG, "--dir", join(tmp, "rel"), "--pubkey", join(tmp, "key", "k.key.pub"),
    "--asset", `linux-x86_64=${APP}`, "--asset", `windows-x86_64=${EXE}`,
    "--asset", `linux-x86_64-deb=${DEB}`, "--asset", `linux-x86_64-rpm=${RPM}`,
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
    expect(errs.length).toBe(4);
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
    expect(check(manifest(), { assetNames: [EXE, DEB, RPM] }).join("\n")).toContain("não é asset");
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

// O que entra por chave de pacote instala como root (item 23): só o .deb e o
// .rpm desta versão, pelo nome exato, e a assinatura tem de ser desse nome.
describe("chaves de pacote (.deb e .rpm)", () => {
  const DEB_KEY = "linux-x86_64-deb";
  const RPM_KEY = "linux-x86_64-rpm";
  const url = (name: string) => `https://github.com/tybadev/tyba-terminal/releases/download/${TAG}/${name}`;
  let key: string;

  // Asset a mais no release, com assinatura VÁLIDA da mesma chave: o que
  // recusa tem de ser a regra do nome, não a criptografia.
  function extra(name: string, bytes: string | Buffer = `conteúdo falso de ${name}\n`) {
    writeFileSync(join(tmp, "rel", name), bytes);
    sign(key, join(tmp, "rel", name));
    return { url: url(name), signature: sig(name) };
  }
  const withExtra = (m: unknown, ...names: string[]) => check(m, { assetNames: [...ALL, ...names] });

  beforeAll(() => {
    key = join(tmp, "key", "k.key");
  });

  test("as quatro plataformas validam, com o nome exato do pacote", () => {
    const m = manifest();
    expect(Object.keys(m.platforms).sort()).toEqual(["linux-x86_64", DEB_KEY, RPM_KEY, "windows-x86_64"]);
    expect(m.platforms[DEB_KEY]).toEqual({ url: url(DEB), signature: sig(DEB) });
    expect(m.platforms[RPM_KEY]).toEqual({ url: url(RPM), signature: sig(RPM) });
    expect(check(m)).toEqual([]);
  });

  test("chave de pacote ausente falha, mesmo com o resto válido", () => {
    for (const k of [DEB_KEY, RPM_KEY]) {
      const m = manifest();
      delete m.platforms[k];
      expect(check(m)).toEqual([`plataforma ${k} ausente`]);
    }
    // E o `build` do sign-release.sh não passa sem elas.
    const dir = join(tmp, "sem-pacote");
    mkdirSync(dir);
    for (const name of [APP, EXE]) {
      copyFileSync(join(tmp, "rel", name), join(dir, name));
      copyFileSync(join(tmp, "rel", `${name}.sig`), join(dir, `${name}.sig`));
    }
    const r = cli(
      "build", "--tag", TAG, "--dir", dir, "--pubkey", join(tmp, "key", "k.key.pub"),
      "--asset", `linux-x86_64=${APP}`, "--asset", `windows-x86_64=${EXE}`,
    );
    expect(r.status).toBe(1);
    expect(r.stderr).toContain(`${DEB_KEY} ausente`);
    expect(r.stderr).toContain(`${RPM_KEY} ausente`);
  });

  test("AppImage no lugar do .deb recusa: pela URL e pela assinatura", () => {
    const m = manifest();
    m.platforms[DEB_KEY] = { ...m.platforms["linux-x86_64"] };
    expect(check(m).join("\n")).toContain(`${APP} não é o pacote desta versão`);
    // URL do .deb com a assinatura da AppImage.
    const n = manifest();
    n.platforms[DEB_KEY].signature = sig(APP);
    expect(check(n).join("\n")).toContain(`platforms.${DEB_KEY}: ${DEB}: assinatura não confere`);
  });

  test("assinatura válida sobre os bytes do .deb, mas com outro nome assinado, recusa", () => {
    // Mesmos bytes do .deb assinados como AppImage: o hash confere, o
    // comentário confiável diz outro arquivo.
    const twin = extra("Tyba_2.2.0_amd64-twin.AppImage", read(DEB));
    const m = manifest();
    m.platforms[DEB_KEY].signature = twin.signature;
    expect(withExtra(m, "Tyba_2.2.0_amd64-twin.AppImage")).toEqual([
      `platforms.${DEB_KEY}: ${DEB}: assinatura é do arquivo "Tyba_2.2.0_amd64-twin.AppImage", não de "${DEB}"`,
    ]);
  });

  test("pacote de outra versão recusa (downgrade)", () => {
    for (const [k, old] of [[DEB_KEY, "Tyba_2.1.2_amd64.deb"], [RPM_KEY, "Tyba-2.1.2-1.x86_64.rpm"]]) {
      const m = manifest();
      m.platforms[k] = extra(old);
      expect(withExtra(m, old)).toEqual([expect.stringContaining(`${old} não é o pacote desta versão`)]);
    }
  });

  test(".deb assinado não vale como .rpm, nem o contrário", () => {
    const m = manifest();
    [m.platforms[DEB_KEY], m.platforms[RPM_KEY]] = [m.platforms[RPM_KEY], m.platforms[DEB_KEY]];
    const errs = check(m);
    expect(errs.length).toBe(2);
    expect(errs.join("\n")).toContain(`platforms.${RPM_KEY}: ${DEB} não é o pacote desta versão`);
    expect(errs.join("\n")).toContain(`platforms.${DEB_KEY}: ${RPM} não é o pacote desta versão`);
    // URL certa, assinatura do outro pacote.
    const n = manifest();
    n.platforms[RPM_KEY].signature = sig(DEB);
    expect(check(n).join("\n")).toContain(`platforms.${RPM_KEY}: ${RPM}: assinatura não confere`);
  });

  test("nome com prefixo, sufixo ou arquitetura a mais recusa", () => {
    for (const [k, bad] of [
      [DEB_KEY, "x-Tyba_2.2.0_amd64.deb"],
      [DEB_KEY, "Tyba_2.2.0_amd64.deb.bak"],
      [DEB_KEY, "Tyba_2.2.0_amd64.deb.AppImage"],
      [DEB_KEY, "Tyba_2.2.0_arm64.deb"],
      [RPM_KEY, "Tyba-2.2.0-2.x86_64.rpm"],
      [RPM_KEY, "Tyba-2.2.0-1.x86_64.rpm.old"],
      [RPM_KEY, "Tyba-2.2.0-1.aarch64.rpm"],
    ]) {
      const m = manifest();
      m.platforms[k] = extra(bad);
      expect(withExtra(m, bad)).toEqual([expect.stringContaining(`${bad} não é o pacote desta versão`)]);
    }
    // Só a caixa muda (sem gravar arquivo: no macOS seria o mesmo do .deb).
    const m = manifest();
    m.platforms[DEB_KEY].url = url(DEB.toLowerCase());
    expect(withExtra(m, DEB.toLowerCase())).toEqual([
      expect.stringContaining(`${DEB.toLowerCase()} não é o pacote desta versão`),
    ]);
  });

  test("pacote não entra por chave que não é de pacote", () => {
    for (const k of ["linux-x86_64", "windows-x86_64", "linux-x86_64-appimage"]) {
      const m = manifest();
      m.platforms[k] = { ...m.platforms[DEB_KEY] };
      expect(check(m).join("\n")).toContain(`platforms.${k}: ${DEB} é pacote`);
    }
  });

  test("chave de pacote de arquitetura que o release não builda recusa", () => {
    for (const k of ["linux-aarch64-deb", "linux-aarch64-rpm", "linux-constructor-deb", "windows-x86_64-deb"]) {
      const m = manifest();
      m.platforms[k] = { ...m.platforms[DEB_KEY] };
      expect(check(m)).toEqual([`platforms.${k}: plataforma de pacote desconhecida`]);
    }
  });
});

test("package-name: o nome exato do pacote, perguntado ao verificador", () => {
  expect(packageName("linux-x86_64-deb", "2.2.0")).toBe(DEB);
  expect(packageName("linux-x86_64-rpm", "2.2.0")).toBe(RPM);
  expect(packageName("linux-x86_64", "2.2.0")).toBeUndefined();
  expect(packageName("constructor", "2.2.0")).toBeUndefined();
  const deb = cli("package-name", "--tag", TAG, "--platform", "linux-x86_64-deb");
  expect([deb.status, deb.stdout]).toEqual([0, `${DEB}\n`]);
  expect(cli("package-name", "--tag", TAG, "--platform", "linux-x86_64-rpm").stdout).toBe(`${RPM}\n`);
  // Chave desconhecida, tag fora do formato e (num verificador anterior aos
  // pacotes) comando desconhecido: erro e nada no stdout. É por aí que o
  // sign-release.sh recusa tag anterior à assinatura de pacotes.
  for (const args of [
    ["package-name", "--tag", TAG, "--platform", "linux-aarch64-deb"],
    ["package-name", "--tag", TAG],
    ["package-name", "--tag", "dry-v2.2.0", "--platform", "linux-x86_64-deb"],
    ["comando-que-nao-existe", "--tag", TAG, "--platform", "linux-x86_64-deb"],
  ]) {
    const r = cli(...args);
    expect(r.status).not.toBe(0);
    expect(r.stdout).toBe("");
  }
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

// Guarda sobre o TEXTO do script (o caminho de assinatura não roda em teste):
// todo programa da assinatura roda com a pasta corrente no checkout limpo da
// tag, só os assets esperados são baixados, e o nome dos pacotes é conferido
// antes de a senha ser pedida.
describe("sign-release.sh: onde os programas rodam e o que é baixado", () => {
  // Instruções inteiras: sem comentário, com as continuações de linha juntas.
  const statements = (text: string) =>
    text
      .replace(/\\\n/g, " ")
      .split("\n")
      .map((l) => l.trim())
      .filter((l) => l && !l.startsWith("#"));
  const script = () => statements(readFileSync(SIGN_RELEASE, "utf8"));

  // Problemas de pasta corrente numa lista de instruções (vazia = certo).
  function cwdProblems(lines: string[]) {
    const problems: string[] = [];
    const RUN = /(?<![\w./$-])(?:bun|bunx|node|npx|tauri)(?=\s)|"\$TAURI"(?=\s+[a-z])|(?<!bun )"\$MANIFEST"(?=\s+[a-z])/g;
    const IN_SRC = /\(cd "\$src" && (?:[A-Z_]+="\$\w+" )*\s*(?:bun|"\$TAURI")\s/g;
    for (const line of lines) {
      if (/^for bin in /.test(line)) continue; // a lista de comandos exigidos
      const code = line.replace(/\b(?:die|echo) ".*$/, ""); // texto de mensagem não executa
      const runs = code.match(RUN)?.length ?? 0;
      const inSrc = code.match(IN_SRC)?.length ?? 0;
      if (runs !== inSrc) problems.push(`fora do checkout limpo: ${line}`);
      // Nenhuma troca de pasta que valha para o resto do script.
      if (/(?:^|[;&|{]\s*)(?:cd|pushd)\s/.test(code)) problems.push(`troca de pasta: ${line}`);
    }
    return problems;
  }

  test("bun e tauri só rodam com a pasta corrente no checkout limpo da tag", () => {
    const lines = script();
    expect(cwdProblems(lines)).toEqual([]);
    // A guarda enxerga as chamadas: install, package-name, previous, keycheck, assinatura e build.
    expect(lines.filter((l) => /\(cd "\$src" && /.test(l)).length).toBe(6);
    // E pega as regressões.
    expect(cwdProblems(['bun "$MANIFEST" build --tag "$tag" --dir "$rel"'])).toHaveLength(1);
    expect(cwdProblems(['prev=$(bun "$MANIFEST" previous --tag "$tag")'])).toHaveLength(1);
    expect(cwdProblems(['(cd "$rel" && bun "$MANIFEST" build --tag "$tag")'])).toHaveLength(1);
    expect(cwdProblems(['KEY="$key" "$TAURI" signer sign "$rel/$f" >/dev/null || die "x"'])).toHaveLength(1);
    expect(cwdProblems(['cd "$rel"'])).toHaveLength(1);
  });

  test("do rascunho só entram os quatro instaladores e o SHA256SUMS", () => {
    const lines = script();
    // Um só ponto preenche a lista, e só com os padrões esperados.
    expect(lines.filter((l) => l.includes("names+=("))).toEqual([
      '*.AppImage|*-setup.exe|*.deb|*.rpm|SHA256SUMS.txt) names+=("$n") ;;',
    ]);
    // O download leva exatamente essa lista, nome a nome.
    expect(lines.filter((l) => l.includes("patterns+=("))).toEqual([
      'for n in "${names[@]}"; do patterns+=(-p "$n"); done',
    ]);
    expect(lines.filter((l) => l.includes("gh release download"))).toEqual([
      'gh release download "$tag" -R "$REPO" -D "$rel" "${patterns[@]}"',
    ]);
  });

  test("o nome dos pacotes e a tag anterior aos pacotes são conferidos antes da senha e da chave", () => {
    const lines = script();
    const at = (needle: string) => {
      const hits = lines.flatMap((l, i) => (l.includes(needle) ? [i] : []));
      expect(hits).toHaveLength(1);
      return hits[0];
    };
    const secret = Math.min(at("read -rsp"), at("op read"));
    for (const needle of [
      "want_deb=$(package_name linux-x86_64-deb)",
      "want_rpm=$(package_name linux-x86_64-rpm)",
      '[ "$deb" = "$want_deb" ] || die',
      '[ "$rpm" = "$want_rpm" ] || die',
    ]) {
      expect(at(needle)).toBeLessThan(secret);
    }
    // O nome vem do verificador da tag, e não saber responder é recusa.
    expect(lines[at("package-name --tag")]).toContain('|| die "o commit $sha da tag $tag é anterior à assinatura de pacotes');
  });
});
