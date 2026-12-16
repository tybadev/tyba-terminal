import { describe, expect, test } from "bun:test";
import { startRereading } from "./rereadEvery";

/** Relógio à mão: guarda o que foi marcado e dispara quando o teste manda. */
function fakeTimers() {
  const pending = new Map<number, () => void>();
  let next = 0;
  return {
    pending,
    set: (fn: () => void) => {
      next += 1;
      pending.set(next, fn);
      return next;
    },
    clear: (id: unknown) => {
      pending.delete(id as number);
    },
    fire() {
      const [id, fn] = [...pending.entries()][0];
      pending.delete(id);
      fn();
    },
  };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

describe("startRereading", () => {
  test("relê a cada volta, sem sobrepor a leitura que ainda não terminou", async () => {
    const t = fakeTimers();
    let reads = 0;
    let finish: () => void = () => {};
    const read = () => {
      reads += 1;
      return new Promise<void>((r) => {
        finish = r;
      });
    };
    startRereading(1000, read, () => false, t);
    expect(reads).toBe(0);
    t.fire();
    expect(reads).toBe(1);
    // Lendo: nada marcado ainda, não dispara uma segunda por cima.
    expect(t.pending.size).toBe(0);
    finish();
    await flush();
    expect(t.pending.size).toBe(1);
    t.fire();
    expect(reads).toBe(2);
  });

  test("página escondida pula a leitura e segue o relógio", async () => {
    const t = fakeTimers();
    let reads = 0;
    startRereading(1000, async () => void (reads += 1), () => true, t);
    t.fire();
    await flush();
    expect(reads).toBe(0);
    expect(t.pending.size).toBe(1);
  });

  test("leitura que falha não para o relógio", async () => {
    const t = fakeTimers();
    let reads = 0;
    startRereading(
      1000,
      () => {
        reads += 1;
        return Promise.reject(new Error("x"));
      },
      () => false,
      t,
    );
    t.fire();
    await flush();
    t.fire();
    await flush();
    expect(reads).toBe(2);
  });

  test("parar cancela o próximo e o que estiver lendo não marca outro", async () => {
    const t = fakeTimers();
    let finish: () => void = () => {};
    const stop = startRereading(
      1000,
      () =>
        new Promise<void>((r) => {
          finish = r;
        }),
      () => false,
      t,
    );
    t.fire();
    stop();
    finish();
    await flush();
    expect(t.pending.size).toBe(0);
  });
});
