import { useTranslation } from "react-i18next";
import { HardDrives, Info, Key } from "@phosphor-icons/react";

/**
 * Host de senha sem conexão aberta (decisão 8 do R2, quadro 8 do RemotoR2):
 * a sessão do daemon não pede nem guarda senha. A peça é a do aviso do `ssh`
 * digitado (`SshTypedNote`); o botão abre a aba SSH de hoje, onde o login
 * acontece. `passphrase`: a chave do Host tem passphrase fora do agente
 * (`ssh.key_needs_session`), e o texto fala dela em vez de senha.
 */
export function RemotePasswordNote({
  alias,
  passphrase = false,
  onOpenSsh,
  onClose,
}: {
  alias: string;
  passphrase?: boolean;
  onOpenSsh: () => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const copy = passphrase ? "remotePassphrase" : "remotePassword";
  return (
    <div
      role="status"
      className="tyba-piece mt-3 mr-2 ml-[18px] grid max-w-[760px] grid-cols-[auto_1fr] gap-x-3 gap-y-1 rounded-[8px] px-3.5 py-3"
    >
      <span className="row-span-4 flex size-7 items-center justify-center rounded-[7px] bg-tyba-blue-tint text-tyba-blue">
        <Key size={16} />
      </span>
      <div className="text-[13px] font-medium text-tyba-text">
        {t(`${copy}Title`, { host: alias })}
      </div>
      <p className="m-0 text-[12px] leading-[18px] text-tyba-text-muted">
        {t(`${copy}Text`, { host: alias })}
      </p>
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <button
          onClick={onOpenSsh}
          className="inline-flex h-7 items-center gap-1.5 rounded-[6px] bg-tyba-green px-3 text-[12px] font-medium text-tyba-text-inverse hover:bg-tyba-green/90"
        >
          <HardDrives size={13} />
          {t("remotePasswordOpenSsh", { host: alias })}
        </button>
        <button
          onClick={onClose}
          className="inline-flex h-7 items-center rounded-[6px] px-3 text-[12px] text-tyba-text-muted hover:text-tyba-text"
        >
          {t("remotePasswordClose")}
        </button>
      </div>
      <p className="m-0 mt-0.5 flex items-center gap-1.5 text-[11.5px] text-tyba-text-faint">
        <Info size={12} className="shrink-0" />
        <span>{t(`${copy}Foot`)}</span>
      </p>
    </div>
  );
}
