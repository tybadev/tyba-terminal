#!/usr/bin/env node
// Monta e confere o `latest.json` do auto-update (Tauri 2, tauri-plugin-updater).
//
// Um só código para os dois lados: `scripts/sign-release.sh` (Mac do dono,
// antes de subir) e o workflow `update-gate.yml` (CI, depois de publicar).
// JavaScript puro, só módulos embutidos (`node:crypto`, `node:fs`): roda em
// `node` (já vem no runner, sem action nem `bun install` na trava) e em `bun`.
//
// Formatos (conferidos no `tauri signer` 2.x):
// - `update-key.pub`: base64 do arquivo de chave pública do minisign
//   ("untrusted comment: …\n" + base64 de "Ed" ‖ key id (8) ‖ chave ed25519 (32)).
// - `<arquivo>.sig`: base64 do arquivo de assinatura do minisign — comentário
//   não confiável, base64 de "ED" ‖ key id ‖ assinatura (64) sobre o BLAKE2b-512
//   do arquivo, "trusted comment: timestamp:…\tfile:<nome>" e a assinatura
//   global (64) sobre assinatura ‖ comentário confiável.
// - `latest.json`: { version, notes, pub_date, platforms: { "<os>-<arch>":
//   { signature: <conteúdo do .sig>, url } } }. O .deb e o .rpm têm chave
//   própria, `linux-<arch>-deb` e `linux-<arch>-rpm` (`linux-<arch>` é a
//   AppImage).
//
// Uso:
//   update-manifest.mjs build  --tag vX --dir D --pubkey P --asset plat=nome …
//   update-manifest.mjs verify --tag vX --dir D --pubkey P [--assets lista.txt]
//   update-manifest.mjs applies --tag vX   (imprime "sim" ou "não"; tag fora do
//                                          formato sai com erro, nunca "não")
//   update-manifest.mjs previous --tag vX --tags lista.txt   (release anterior)
//   update-manifest.mjs package-name --tag vX --platform linux-x86_64-deb
//                                          (nome exato do pacote; chave que o
//                                          verificador não conhece sai com erro)
//   update-manifest.mjs keycheck --pubkey P [--conf tauri.conf.json] [--prev P0]
//                                [--rotated-from M] --allow-rotation 0|1

import { createHash, createPublicKey, verify as edVerify } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export const REPO = "tybadev/tyba-terminal";
export const NOTES = "O que mudou: https://tyba.dev/pt-br/changelog";
// Plataformas que todo release com updater tem de trazer. O macOS entra aqui
// quando o certificado da Apple chegar.
export const REQUIRED_PLATFORMS = [
  "linux-x86_64",
  "linux-x86_64-deb",
  "linux-x86_64-rpm",
  "windows-x86_64",
];
// O pacote de cada chave de pacote, pelo nome exato que o bundler dá e que o
// app exige no comentário confiável (`signed_name_fits` em
// src-tauri/src/update/package.rs): o que entra por estas chaves instala
// como root. Só as arquiteturas que o release builda.
const PACKAGE_NAMES = {
  "linux-x86_64-deb": (version) => `Tyba_${version}_amd64.deb`,
  "linux-x86_64-rpm": (version) => `Tyba-${version}-1.x86_64.rpm`,
};
// A trava vale a partir da primeira versão com updater.
export const FIRST_GATED = [2, 2, 0];

export const MISSING_KEY_MSG =
  "chave pública de update ausente: o dono gera o par fora do TYBA " +
  "(docs/SECURITY.md, \"Canal de atualização\"), guarda a privada só no 1Password " +
  "e versiona só o .pub em src-tauri/update-key.pub";

/** Nome exato do pacote de uma chave de pacote nesta versão, ou undefined. */
export function packageName(platform, version) {
  return Object.hasOwn(PACKAGE_NAMES, platform) ? PACKAGE_NAMES[platform](version) : undefined;
}

const SAFE_NAME = /^[A-Za-z0-9][A-Za-z0-9._+-]*$/;

const TAG_RE = /^v(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?$/;

function parseTag(tag) {
  const m = TAG_RE.exec(tag ?? "");
  if (!m) throw new Error(`tag fora do formato vX.Y.Z: ${tag}`);
  return { nums: m.slice(1, 4).map(Number), pre: m[4] ?? "" };
}

/** `v2.2.0` → `2.2.0`; recusa o que não for vX.Y.Z (com sufixo opcional). */
export function versionOfTag(tag) {
  parseTag(tag);
  return tag.slice(1);
}

/** Ordem de versão: números, e a pré-release antes da final. */
export function compareTags(a, b) {
  const x = parseTag(a);
  const y = parseTag(b);
  for (let i = 0; i < 3; i++) {
    if (x.nums[i] !== y.nums[i]) return x.nums[i] - y.nums[i];
  }
  if (x.pre === y.pre) return 0;
  if (!x.pre) return 1;
  if (!y.pre) return -1;
  return x.pre < y.pre ? -1 : 1;
}

/**
 * A trava vale para tags vX.Y.Z >= 2.2.0 (pré-release da 2.2.0 incluída).
 * Falha fechado: tag fora do formato lança erro, nunca vira "não se aplica".
 */
export function gateApplies(tag) {
  const { nums } = parseTag(tag);
  for (let i = 0; i < 3; i++) {
    if (nums[i] !== FIRST_GATED[i]) return nums[i] > FIRST_GATED[i];
  }
  return true;
}

/** O release publicado imediatamente anterior a `tag` (ou undefined). */
export function previousTag(tags, tag) {
  parseTag(tag);
  let best;
  for (const t of tags) {
    if (!TAG_RE.test(t) || compareTags(t, tag) >= 0) continue;
    if (best === undefined || compareTags(t, best) > 0) best = t;
  }
  return best;
}

/**
 * Continuidade da chave pública: a do `tauri.conf.json` (quando existir, F2)
 * tem de ser a de `update-key.pub`, e esta tem de ser a do release anterior.
 * Trocar de chave só com rotação explícita E com o marcador
 * `src-tauri/update-key.rotated-from` contendo a chave do release anterior.
 * `undefined` = não existe (conf sem pubkey, release anterior sem chave).
 */
export function keyContinuityErrors({ pub, confPubkey, prevPub, rotatedFrom, allowRotation }) {
  const norm = (s) => (s ?? "").trim();
  const errors = [];
  if (confPubkey !== undefined && norm(confPubkey) !== norm(pub)) {
    errors.push("plugins.updater.pubkey do tauri.conf.json difere de src-tauri/update-key.pub");
  }
  if (prevPub === undefined || norm(prevPub) === norm(pub)) return errors;
  if (!allowRotation) {
    errors.push("a chave pública mudou desde o release anterior; trocar de chave exige --rotate-key");
  } else if (norm(rotatedFrom) !== norm(prevPub)) {
    errors.push(
      "rotação sem marcador: src-tauri/update-key.rotated-from tem de conter a chave pública do release anterior",
    );
  }
  return errors;
}

/** `plugins.updater.pubkey` do tauri.conf.json, ou undefined se não houver. */
export function confPubkeyOf(conf) {
  const v = conf?.plugins?.updater?.pubkey;
  return typeof v === "string" ? v : undefined;
}

/**
 * Base64 estrito, como o cliente em Rust: só o alfabeto padrão, padding
 * correto, comprimento múltiplo de 4 e ida e volta idêntica (o
 * `Buffer.from(…, "base64")` do Node aceita lixo e ignora o que não entende).
 */
export function decodeBase64Strict(s, what) {
  if (
    typeof s !== "string" ||
    !/^[A-Za-z0-9+/]*={0,2}$/.test(s) ||
    s.length % 4 !== 0 ||
    Buffer.from(s, "base64").toString("base64") !== s
  ) {
    throw new Error(`${what}: base64 inválido`);
  }
  return Buffer.from(s, "base64");
}

export function releaseUrl(tag, name, repo = REPO) {
  return `https://github.com/${repo}/releases/download/${tag}/${name}`;
}

function decodeMinisignFile(b64, what) {
  const text = decodeBase64Strict(b64, what).toString("utf8");
  const lines = text.split("\n").map((l) => l.replace(/\r$/, ""));
  if (!lines[0]?.startsWith("untrusted comment:")) {
    throw new Error(`${what} não é um arquivo do minisign em base64`);
  }
  return lines;
}

/** Lê o conteúdo de `update-key.pub` (base64 do .pub do minisign). */
export function parsePublicKey(pubB64) {
  const lines = decodeMinisignFile(pubB64, "chave pública");
  const raw = decodeBase64Strict(lines[1] ?? "", "chave pública");
  if (raw.length !== 42 || raw.subarray(0, 2).toString("latin1") !== "Ed") {
    throw new Error("chave pública do minisign malformada");
  }
  const key = createPublicKey({
    key: { kty: "OKP", crv: "Ed25519", x: raw.subarray(10).toString("base64url") },
    format: "jwk",
  });
  return { keyId: raw.subarray(2, 10), key };
}

/**
 * Confere a assinatura do Tauri (`signature` do latest.json, igual ao .sig)
 * sobre os bytes do arquivo. Lança erro com o motivo se não bater.
 */
export function verifySignature(pub, sigB64, data, expectedName) {
  const lines = decodeMinisignFile(sigB64, "assinatura");
  const sig = decodeBase64Strict(lines[1] ?? "", "assinatura");
  if (sig.length !== 74) throw new Error("assinatura malformada");
  // "ED" = pré-hash BLAKE2b-512, o único que o `tauri signer` gera.
  if (sig.subarray(0, 2).toString("latin1") !== "ED") {
    throw new Error("algoritmo de assinatura inesperado (esperado ED, pré-hash)");
  }
  if (!sig.subarray(2, 10).equals(pub.keyId)) {
    throw new Error("assinatura feita por outra chave (key id não bate)");
  }
  const digest = createHash("blake2b512").update(data).digest();
  if (!edVerify(null, digest, pub.key, sig.subarray(10))) {
    throw new Error("assinatura não confere com o arquivo");
  }
  const prefix = "trusted comment: ";
  if (!lines[2]?.startsWith(prefix)) throw new Error("assinatura sem comentário confiável");
  const trusted = lines[2].slice(prefix.length);
  const global = decodeBase64Strict(lines[3] ?? "", "assinatura global");
  const signed = Buffer.concat([sig.subarray(10), Buffer.from(trusted, "utf8")]);
  if (global.length !== 64 || !edVerify(null, signed, pub.key, global)) {
    throw new Error("assinatura global (comentário confiável) não confere");
  }
  if (expectedName !== undefined) {
    const file = /(?:^|\t)file:(.*)$/.exec(trusted)?.[1];
    if (file !== expectedName) {
      throw new Error(`assinatura é do arquivo "${file}", não de "${expectedName}"`);
    }
  }
}

/** assets: [{ platform, name, signature }] → objeto do latest.json. */
export function buildManifest({ tag, assets, pubDate, repo = REPO }) {
  const platforms = {};
  for (const { platform, name, signature } of assets) {
    if (!SAFE_NAME.test(name)) throw new Error(`nome de asset inesperado: ${name}`);
    platforms[platform] = { signature: signature.trim(), url: releaseUrl(tag, name, repo) };
  }
  return { version: versionOfTag(tag), notes: NOTES, pub_date: pubDate, platforms };
}

/**
 * Confere o latest.json contra a tag, os assets do release e a chave pública.
 * `readAsset(name)` devolve os bytes do asset baixado. Devolve a lista de
 * problemas (vazia = válido).
 */
export function checkManifest(manifest, { tag, pubB64, assetNames, readAsset, repo = REPO }) {
  const errors = [];
  let pub;
  try {
    pub = parsePublicKey(pubB64);
  } catch (e) {
    return [`chave pública: ${e.message}`];
  }
  if (typeof manifest !== "object" || manifest === null) return ["latest.json não é um objeto"];
  let expectedVersion;
  try {
    expectedVersion = versionOfTag(tag);
  } catch (e) {
    return [e.message];
  }
  if (manifest.version !== expectedVersion) {
    errors.push(`version "${manifest.version}" não bate com a tag ${tag}`);
  }
  if (typeof manifest.pub_date !== "string" || Number.isNaN(Date.parse(manifest.pub_date))) {
    errors.push("pub_date ausente ou inválido");
  }
  const platforms = manifest.platforms;
  if (typeof platforms !== "object" || platforms === null) {
    return [...errors, "latest.json sem platforms"];
  }
  for (const p of REQUIRED_PLATFORMS) {
    if (!(p in platforms)) errors.push(`plataforma ${p} ausente`);
  }
  const prefix = releaseUrl(tag, "", repo);
  for (const [platform, entry] of Object.entries(platforms)) {
    const where = `platforms.${platform}`;
    if (typeof entry?.url !== "string" || typeof entry?.signature !== "string") {
      errors.push(`${where}: sem url ou signature`);
      continue;
    }
    if (!entry.url.startsWith(prefix)) {
      errors.push(`${where}: url fora deste release (${entry.url})`);
      continue;
    }
    const name = entry.url.slice(prefix.length);
    if (!SAFE_NAME.test(name)) {
      errors.push(`${where}: nome de asset inesperado (${name})`);
      continue;
    }
    // Chave de pacote só aceita o pacote desta versão, por igualdade; pacote
    // só entra por chave de pacote. A assinatura é conferida contra esse
    // mesmo nome logo abaixo.
    if (/-(deb|rpm)$/.test(platform)) {
      const expected = packageName(platform, expectedVersion);
      if (expected === undefined) {
        errors.push(`${where}: plataforma de pacote desconhecida`);
        continue;
      }
      if (name !== expected) {
        errors.push(`${where}: ${name} não é o pacote desta versão (esperado ${expected})`);
        continue;
      }
    } else if (/\.(deb|rpm)$/i.test(name)) {
      errors.push(`${where}: ${name} é pacote e só vale em chave de pacote`);
      continue;
    }
    if (assetNames && !assetNames.includes(name)) {
      errors.push(`${where}: ${name} não é asset deste release`);
      continue;
    }
    let data;
    try {
      data = readAsset(name);
    } catch {
      errors.push(`${where}: ${name} não foi baixado`);
      continue;
    }
    try {
      verifySignature(pub, entry.signature, data, name);
    } catch (e) {
      errors.push(`${where}: ${name}: ${e.message}`);
    }
  }
  return errors;
}

function readPubKey(path) {
  if (!existsSync(path)) throw new Error(MISSING_KEY_MSG);
  const b64 = readFileSync(path, "utf8").trim();
  if (!b64) throw new Error(MISSING_KEY_MSG);
  return b64;
}

function parseArgs(argv) {
  const opts = { asset: [] };
  for (let i = 0; i < argv.length; i += 2) {
    const k = argv[i]?.replace(/^--/, "");
    const v = argv[i + 1];
    if (!k || v === undefined) throw new Error(`argumento incompleto: ${argv[i]}`);
    if (k === "asset") opts.asset.push(v);
    else opts[k] = v;
  }
  return opts;
}

function verifyDir(dir, tag, pubB64, assetNames) {
  const manifestPath = join(dir, "latest.json");
  if (!existsSync(manifestPath)) return ["latest.json ausente"];
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  } catch (e) {
    return [`latest.json ilegível: ${e.message}`];
  }
  return checkManifest(manifest, {
    tag,
    pubB64,
    assetNames,
    readAsset: (name) => readFileSync(join(dir, name)),
  });
}

function main(argv) {
  const [cmd, ...rest] = argv;
  const o = parseArgs(rest);
  if (cmd === "applies") {
    console.log(gateApplies(o.tag) ? "sim" : "não");
    return 0;
  }
  if (cmd === "previous") {
    if (!o.tags) throw new Error("falta --tags");
    const tags = readFileSync(o.tags, "utf8").split("\n").map((s) => s.trim()).filter(Boolean);
    const prev = previousTag(tags, o.tag);
    if (prev) console.log(prev);
    return 0;
  }
  if (cmd === "package-name") {
    const name = packageName(o.platform, versionOfTag(o.tag));
    if (name === undefined) throw new Error(`chave de pacote desconhecida: ${o.platform}`);
    console.log(name);
    return 0;
  }
  if (cmd === "keycheck") {
    if (!o.pubkey) throw new Error("falta --pubkey");
    if (o["allow-rotation"] !== "0" && o["allow-rotation"] !== "1") {
      throw new Error("falta --allow-rotation 0|1");
    }
    const pub = readPubKey(o.pubkey);
    parsePublicKey(pub);
    const opt = (k) => (o[k] ? readFileSync(o[k], "utf8") : undefined);
    const errors = keyContinuityErrors({
      pub,
      confPubkey: o.conf ? confPubkeyOf(JSON.parse(opt("conf"))) : undefined,
      prevPub: opt("prev"),
      rotatedFrom: opt("rotated-from"),
      allowRotation: o["allow-rotation"] === "1",
    });
    if (errors.length) {
      for (const e of errors) console.error(`chave de update: ${e}`);
      return 1;
    }
    console.log("ok: chave pública de update consistente");
    return 0;
  }
  if (cmd !== "build" && cmd !== "verify") {
    console.error("uso: update-manifest.mjs build|verify|applies|previous|package-name|keycheck …");
    return 2;
  }
  for (const k of ["tag", "dir", "pubkey"]) {
    if (!o[k]) throw new Error(`falta --${k}`);
  }
  const pubB64 = readPubKey(o.pubkey);
  if (cmd === "build") {
    const assets = o.asset.map((spec) => {
      const [platform, name] = spec.split("=");
      if (!platform || !name) throw new Error(`--asset espera plataforma=nome: ${spec}`);
      const signature = readFileSync(join(o.dir, `${name}.sig`), "utf8");
      return { platform, name, signature };
    });
    const manifest = buildManifest({ tag: o.tag, assets, pubDate: new Date().toISOString().replace(/\.\d{3}Z$/, "Z") });
    writeFileSync(join(o.dir, "latest.json"), JSON.stringify(manifest, null, 2) + "\n");
  }
  const assetNames = o.assets
    ? readFileSync(o.assets, "utf8").split("\n").map((s) => s.trim()).filter(Boolean)
    : undefined;
  const errors = verifyDir(o.dir, o.tag, pubB64, assetNames);
  if (errors.length) {
    for (const e of errors) console.error(`latest.json inválido: ${e}`);
    return 1;
  }
  console.log(`ok: latest.json de ${o.tag} confere com a chave pública e os assets`);
  return 0;
}

if (import.meta.main ?? process.argv[1]?.endsWith("update-manifest.mjs")) {
  try {
    process.exitCode = main(process.argv.slice(2));
  } catch (e) {
    console.error(e.message);
    process.exitCode = 1;
  }
}
