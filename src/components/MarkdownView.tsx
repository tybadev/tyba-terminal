import { useEffect, useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";

import { highlightBlock, langForFence, langForFile, type TokenSpan } from "@/lib/highlight";
import { isRemoteUrl, safeMarkdownUrl } from "@/lib/markdownUrl";
import { isMermaidFence, renderMermaid, type MermaidResult } from "@/lib/mermaid";

function useTokens(lines: string[], lang: string | null, dark: boolean) {
  const [tokens, setTokens] = useState<TokenSpan[][] | null>(null);
  useEffect(() => {
    setTokens(null);
    if (!lang) return;
    let alive = true;
    void highlightBlock(lines, lang, dark ? "mono-dark" : "vitesse-dark")
      .then((r) => {
        if (alive) setTokens(r);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [lines, lang, dark]);
  return tokens;
}

function MarkdownCode({ code, lang, dark }: { code: string; lang: string | null; dark: boolean }) {
  const body = code.replace(/\n+$/, "");
  const lines = useMemo(() => body.split("\n"), [body]);
  const tokens = useTokens(lines, lang, dark);
  return (
    <pre className="files-md-pre">
      <code>
        {tokens
          ? tokens.map((line, i) => (
              <div key={i}>
                {line.length === 0
                  ? "\n"
                  : line.map((tk, j) => (
                      <span key={j} style={{ color: tk.color }}>
                        {tk.text}
                      </span>
                    ))}
              </div>
            ))
          : body}
      </code>
    </pre>
  );
}

/**
 * Bloco ```mermaid desenhado. Enquanto a lib carrega, e quando o diagrama não
 * pode ser desenhado (sintaxe, tamanho), fica o bloco de código de sempre.
 */
function MermaidBlock({ code, dark }: { code: string; dark: boolean }) {
  const { t } = useTranslation();
  const id = `tyba-mermaid-${useId().replace(/[^\w-]/g, "")}`;
  const [result, setResult] = useState<MermaidResult | null>(null);
  useEffect(() => {
    let alive = true;
    // A fonte entra na config para a lib medir o texto com a mesma do desenho.
    const font = getComputedStyle(document.documentElement)
      .getPropertyValue("--tyba-font-sans")
      .trim();
    void renderMermaid(id, code, dark, font || undefined).then((r) => {
      if (alive) setResult(r);
    });
    return () => {
      alive = false;
    };
  }, [id, code, dark]);
  if (result?.ok) {
    return (
      <div className="files-md-mermaid">
        {/* SVG da lib, já passado por `inertSvg` (src/lib/mermaid.ts). */}
        <div style={{ width: result.width }} dangerouslySetInnerHTML={{ __html: result.svg }} />
      </div>
    );
  }
  return (
    <>
      <MarkdownCode code={code} lang={null} dark={dark} />
      {result && (
        <p className="files-md-mermaid-note">
          {t(result.reason === "too-large" ? "filesMermaidTooLarge" : "filesMermaidInvalid")}
        </p>
      )}
    </>
  );
}

/**
 * Markdown renderizado (GFM). Imagem remota não carrega; link não navega,
 * a não ser que `onLink` decida o que fazer com ele.
 */
export function MarkdownView({
  text,
  dark,
  compact = false,
  mermaid = false,
  onLink,
}: {
  text: string;
  dark: boolean;
  /** Sem o respiro do editor e com títulos menores (PR, comentário). */
  compact?: boolean;
  /** Desenha os blocos ```mermaid (só o preview da tela de Arquivos liga). */
  mermaid?: boolean;
  /** Clique num link (o `href` como está no texto). */
  onLink?: (href: string) => void;
}) {
  const components = useMemo<Components>(
    () => ({
      img(props) {
        const { src, alt } = props;
        return typeof src === "string" && src.length > 0 && !isRemoteUrl(src) ? (
          <img src={src} alt={alt ?? ""} className="max-w-full" />
        ) : (
          <span className="text-tyba-text-faint">{alt ?? ""}</span>
        );
      },
      a(props) {
        const { href, children } = props;
        return (
          <a
            href={href || undefined}
            onClick={(e) => {
              e.preventDefault();
              if (href && onLink) onLink(href);
            }}
          >
            {children}
          </a>
        );
      },
      pre(props) {
        return <>{props.children}</>;
      },
      code(props) {
        const { className, children } = props;
        const code = String(children ?? "");
        const match = /language-([\w-]+)/.exec(className || "");
        if (!match && !code.includes("\n")) {
          return <code className="files-md-inline">{children}</code>;
        }
        if (mermaid && isMermaidFence(match?.[1])) {
          return <MermaidBlock code={code.replace(/\n+$/, "")} dark={dark} />;
        }
        return (
          <MarkdownCode code={code} lang={match ? langForFence(match[1]) : null} dark={dark} />
        );
      },
    }),
    [dark, mermaid, onLink],
  );
  return (
    <div className={compact ? "files-markdown tyba-md-compact" : "files-markdown"}>
      <ReactMarkdown remarkPlugins={[remarkGfm]} urlTransform={safeMarkdownUrl} components={components}>
        {text}
      </ReactMarkdown>
    </div>
  );
}

/** Fonte só leitura com realce (Shiki) — a leitura do arquivo sem editor. */
export function HighlightedSource({ text, path, dark }: { text: string; path: string; dark: boolean }) {
  const lines = useMemo(() => text.split("\n"), [text]);
  const tokens = useTokens(lines, langForFile(path), dark);
  return (
    <div className="min-w-0 py-3 font-mono text-[12px] leading-[1.5] text-tyba-text">
      {lines.map((raw, i) => {
        const line = tokens?.[i];
        return (
          <div key={i} className="whitespace-pre px-4">
            {line
              ? line.length === 0
                ? " "
                : line.map((tk, j) => (
                    <span key={j} style={{ color: tk.color }}>
                      {tk.text}
                    </span>
                  ))
              : raw === ""
                ? " "
                : raw}
          </div>
        );
      })}
    </div>
  );
}
