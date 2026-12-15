export function isRemoteUrl(url: string): boolean {
  const u = url.trim().toLowerCase();
  return (
    u.startsWith("http://") || u.startsWith("https://") || u.startsWith("//")
  );
}

export function isDangerousUrl(url: string): boolean {
  const u = url.trim().toLowerCase();
  return (
    u.startsWith("javascript:") ||
    u.startsWith("vbscript:") ||
    u.startsWith("data:text/html")
  );
}

export function safeMarkdownUrl(url: string): string {
  if (isRemoteUrl(url) || isDangerousUrl(url)) return "";
  return url;
}

/**
 * O arquivo da sessão para onde aponta um link do markdown aberto em
 * `fromRel` (caminho relativo à raiz), ou `null` se o link não é um arquivo
 * local: âncora sozinha, esquema (`https:`, `mailto:`), ou caminho que sai da
 * raiz. `/x` vale a partir da raiz. Âncora e query caem.
 */
export function localLinkTarget(fromRel: string, href: string): string | null {
  const raw = href.trim().split(/[?#]/)[0];
  if (!raw || raw.startsWith("//") || /^[a-z][a-z0-9+.-]*:/i.test(raw)) return null;
  let path: string;
  try {
    path = decodeURIComponent(raw);
  } catch {
    return null;
  }
  const parts = path.startsWith("/") ? [] : fromRel.split("/").slice(0, -1);
  for (const seg of path.split("/")) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") {
      if (parts.length === 0) return null;
      parts.pop();
    } else {
      parts.push(seg);
    }
  }
  return parts.length > 0 ? parts.join("/") : null;
}
