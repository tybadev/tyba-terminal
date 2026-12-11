import { describe, expect, test } from "bun:test";

import { dropPointToCss, dropText, paneAtPoint, shellQuotePath } from "./fileDrop";

describe("shellQuotePath", () => {
  test("wraps a plain path in single quotes", () => {
    expect(shellQuotePath("/tmp/a.png")).toBe("'/tmp/a.png'");
  });

  test("keeps spaces and double quotes literal", () => {
    expect(shellQuotePath('/tmp/Screen Shot "1".png')).toBe(
      `'/tmp/Screen Shot "1".png'`,
    );
  });

  test("escapes single quotes by closing, escaping and reopening", () => {
    expect(shellQuotePath("/tmp/it's.png")).toBe(`'/tmp/it'\\''s.png'`);
  });

  test("keeps shell metacharacters inert inside the quotes", () => {
    expect(shellQuotePath("/tmp/$(rm -rf ~);`x`&|.png")).toBe(
      "'/tmp/$(rm -rf ~);`x`&|.png'",
    );
  });

  test("keeps unicode as is", () => {
    expect(shellQuotePath("/Users/x/Área de Trabalho/captura 日本 🙂.png")).toBe(
      "'/Users/x/Área de Trabalho/captura 日本 🙂.png'",
    );
  });

  test("refuses newlines and other control characters", () => {
    expect(shellQuotePath("/tmp/a\nrm -rf ~")).toBeNull();
    expect(shellQuotePath("/tmp/a\rb")).toBeNull();
    expect(shellQuotePath("/tmp/a\x1b[201~b")).toBeNull();
    expect(shellQuotePath("/tmp/a\x00b")).toBeNull();
    expect(shellQuotePath("/tmp/a\x7fb")).toBeNull();
    expect(shellQuotePath("/tmp/a\x9bb")).toBeNull();
    expect(shellQuotePath("")).toBeNull();
  });
});

describe("dropText", () => {
  test("joins quoted paths with a space and ends with one, no Enter", () => {
    const text = dropText(["/tmp/a.png", "/tmp/b c.png"]);
    expect(text).toBe("'/tmp/a.png' '/tmp/b c.png' ");
    expect(text).not.toMatch(/[\r\n]/);
  });

  test("leaves refused paths out", () => {
    expect(dropText(["/tmp/a\nb", "/tmp/ok.png"])).toBe("'/tmp/ok.png' ");
  });

  test("is null when nothing is left", () => {
    expect(dropText([])).toBeNull();
    expect(dropText(["/tmp/a\nb"])).toBeNull();
  });
});

describe("paneAtPoint", () => {
  const panes = [
    { session: "left", left: 0, top: 0, width: 100, height: 200 },
    { session: "right", left: 100, top: 0, width: 100, height: 200 },
    { session: "hidden", left: 0, top: 0, width: 0, height: 0 },
  ];

  test("picks the pane under the point", () => {
    expect(paneAtPoint({ x: 10, y: 10 }, panes)).toBe("left");
    expect(paneAtPoint({ x: 150, y: 199 }, panes)).toBe("right");
  });

  test("the shared edge belongs to the pane that starts there", () => {
    expect(paneAtPoint({ x: 100, y: 50 }, panes)).toBe("right");
  });

  test("outside every pane is null", () => {
    expect(paneAtPoint({ x: 250, y: 10 }, panes)).toBeNull();
    expect(paneAtPoint({ x: 10, y: 200 }, panes)).toBeNull();
  });

  test("a hidden pane never wins", () => {
    expect(paneAtPoint({ x: 0, y: 0 }, [panes[2]])).toBeNull();
  });
});

describe("dropPointToCss", () => {
  test("macOS/Linux: view points divided by the page zoom", () => {
    expect(
      dropPointToCss({ x: 250, y: 125 }, { windows: false, devicePixelRatio: 2, zoom: 1.25 }),
    ).toEqual({ x: 200, y: 100 });
  });

  test("Windows: physical pixels divided by devicePixelRatio", () => {
    expect(
      dropPointToCss({ x: 300, y: 150 }, { windows: true, devicePixelRatio: 1.5, zoom: 1.25 }),
    ).toEqual({ x: 200, y: 100 });
  });
});
