import { describe, expect, test } from "bun:test";

import { createHelloCache } from "./remoteHelloCache";

describe("hello_list por Host com cache curto (gate C3 do R2)", () => {
  test("junta o pedido em voo e reusa dentro do prazo", async () => {
    let clock = 0;
    const calls: string[] = [];
    const list = createHelloCache(
      async (hostId: string) => {
        calls.push(hostId);
        return `lista de ${hostId}`;
      },
      10_000,
      () => clock,
    );
    const [a, b] = await Promise.all([list("host-a"), list("host-a")]);
    expect(a).toBe("lista de host-a");
    expect(b).toBe(a);
    clock = 9_000;
    await list("host-a");
    await list("host-b");
    expect(calls).toEqual(["host-a", "host-b"]);
    clock = 20_000;
    await list("host-a");
    expect(calls).toEqual(["host-a", "host-b", "host-a"]);
  });

  test("host que falhou não é sondado de novo dentro do prazo", async () => {
    let clock = 0;
    let calls = 0;
    const list = createHelloCache(
      async () => {
        calls += 1;
        throw new Error("sem conexão");
      },
      10_000,
      () => clock,
    );
    await expect(list("host-a")).rejects.toThrow("sem conexão");
    await expect(list("host-a")).rejects.toThrow("sem conexão");
    expect(calls).toBe(1);
    clock = 11_000;
    await expect(list("host-a")).rejects.toThrow("sem conexão");
    expect(calls).toBe(2);
  });
});
