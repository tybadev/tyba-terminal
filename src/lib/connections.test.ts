import { describe, expect, test } from "bun:test";

import { filterHosts, hostAuthLabel } from "./connections";
import type { Host } from "./ipc";

const host = (over: Partial<Host>): Host => ({
  id: "h1",
  alias: "lab",
  hostname: "host.example",
  port: null,
  username: "dev",
  identity_file: null,
  proxy_jump: null,
  group_id: null,
  color: null,
  notes: null,
  position: 0,
  tunnels: [],
  created_at: "",
  last_connected_at: null,
  ...over,
});

describe("hostAuthLabel", () => {
  test("arquivo de chave mostra só o nome do arquivo", () => {
    expect(
      hostAuthLabel(host({ auth_method: "file", identity_file: "~/.ssh/id_test" })),
    ).toEqual({ key: "connectionsAuthKey", name: "id_test" });
  });

  test("auto com arquivo (Host de antes do campo) conta como chave", () => {
    expect(hostAuthLabel(host({ identity_file: "/k/id_other" }))).toEqual({
      key: "connectionsAuthKey",
      name: "id_other",
    });
  });

  test("agente, senha e automático", () => {
    expect(hostAuthLabel(host({ auth_method: "agent" })).key).toBe(
      "connectionsAuthAgent",
    );
    expect(hostAuthLabel(host({ auth_method: "password" })).key).toBe(
      "connectionsAuthPassword",
    );
    expect(hostAuthLabel(host({})).key).toBe("connectionsAuthAuto");
  });
});

describe("filterHosts", () => {
  const list = [
    host({ id: "a", alias: "web-01", hostname: "a.example", username: "deploy" }),
    host({ id: "b", alias: "db", hostname: "b.example", username: null }),
  ];

  test("vazio devolve tudo", () => {
    expect(filterHosts(list, "  ")).toBe(list);
  });

  test("casa apelido, host e usuário sem caixa", () => {
    expect(filterHosts(list, "WEB").map((h) => h.id)).toEqual(["a"]);
    expect(filterHosts(list, "b.exa").map((h) => h.id)).toEqual(["b"]);
    expect(filterHosts(list, "deploy").map((h) => h.id)).toEqual(["a"]);
    expect(filterHosts(list, "nada")).toEqual([]);
  });
});
