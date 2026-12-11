//! Política do aviso do sistema: quando sai e como soa.
//!
//! Até aqui todo aviso de agente saía igual. Num setup com um agente isso não
//! incomoda; com quatro, "preciso de você agora" e "terminei" competem pelo
//! mesmo som, e o dono aprende a ignorar os dois. Separar é o que devolve
//! significado ao barulho.
//!
//! A resolução é função pura de propósito — ela decide a partir do que está
//! gravado, e quem lê o banco fica de fora. É o que permite testar o default
//! sem SQLite e sem tocar o `AppHandle`.

/// Por que o aviso está saindo.
///
/// São duas urgências diferentes, não dois rótulos: pedido interrompe (o agente
/// está parado até alguém responder), conclusão pode esperar (o trabalho já
/// aconteceu). É essa diferença que o som carrega.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyKind {
    /// O agente está bloqueado — aprovação pendente ou pergunta aberta.
    Request,
    /// O turno terminou.
    Done,
    /// O **palpite** de que um agente sem hook está esperando alguém, deduzido
    /// da tela.
    ///
    /// Espécie própria, e não um `Request` de outra origem, porque a diferença
    /// não é de urgência: é de certeza. `Request` é o agente falando por um
    /// hook — o TYBA sabe. Este aqui é o TYBA lendo a tela de um programa que
    /// não faz ideia de que está sendo lido, e que pode mudar a interface na
    /// próxima versão sem avisar. Quem quiser o palpite liga só ele, e quem
    /// cansar dos erros desliga só ele; misturá-los tiraria do usuário a
    /// escolha que importa, porque desligar o palpite desligaria o fato junto.
    ///
    /// Nasce desligada — ver [`default_enabled`].
    ObservedRequest,
    /// O prompt de permissão do próprio Claude abriu no terminal da sessão.
    ///
    /// É um pedido de fato (o hook `PermissionRequest` declarou), e por isso
    /// lê e grava **a mesma preferência** de [`NotifyKind::Request`]: para o
    /// usuário, "o agente parou pedindo permissão" é uma coisa só, venha a
    /// pergunta do gate do TYBA ou do prompt nativo. Espécie separada só para
    /// o core saber de onde o aviso saiu — nunca um interruptor a mais.
    NativePrompt,
    /// O uso da conta cruzou 85% de uma janela de limite (ver
    /// `agent::usage::LimitTracker`).
    ///
    /// Espécie própria porque o quadro de Configurações dá a ela um interruptor
    /// próprio ("O limite de uso está perto"): não é o agente parado esperando
    /// alguém, é um aviso de que ele vai parar em breve. Quem desliga o pedido
    /// não perde este, e vice-versa.
    UsageLimit,
}

impl NotifyKind {
    /// Chaves fixas: mudá-las faz a preferência já gravada deixar de ser
    /// encontrada, e o usuário volta ao default sem ter mexido em nada.
    pub const fn enabled_key(self) -> &'static str {
        match self {
            NotifyKind::Request | NotifyKind::NativePrompt => "pref.notify.request.enabled",
            NotifyKind::Done => "pref.notify.done.enabled",
            NotifyKind::ObservedRequest => "pref.notify.observed_request.enabled",
            NotifyKind::UsageLimit => "pref.notify.usage_limit.enabled",
        }
    }

    pub const fn sound_key(self) -> &'static str {
        match self {
            NotifyKind::Request | NotifyKind::NativePrompt => "pref.notify.request.sound",
            NotifyKind::Done => "pref.notify.done.sound",
            NotifyKind::ObservedRequest => "pref.notify.observed_request.sound",
            NotifyKind::UsageLimit => "pref.notify.usage_limit.sound",
        }
    }
}

/// A espécie nasce ligada?
///
/// `Request` e `Done` nascem ligadas: o agente com hook **declarou** que precisa
/// de alguém, e o usuário que criou aquela sessão pelo TYBA já consentiu com o
/// arranjo inteiro.
///
/// `ObservedRequest` nasce **desligada**, e a razão não é timidez. A guarda que
/// decide quem pode interromper — o `notifies` do manifesto — é declarada por
/// **nós**, nos manifestos embutidos. Com o padrão ligado, o usuário consentiria
/// uma vez ao conceito e daí em diante o TYBA escolheria por release quem tem
/// licença de interromper a máquina dele. E o palpite é de tela, não de hook:
/// o agente deduzido mostra "sem sinal" em vez de cor quando a tela não diz o
/// estado, e a notificação dele não deveria nascer tão barulhenta quanto a do
/// agente com hook.
pub const fn default_enabled(kind: NotifyKind) -> bool {
    match kind {
        // O limite nasce ligado: é o aviso que já saía antes de ter
        // interruptor (pela preferência de pedido), e é fato da conta, não
        // palpite.
        NotifyKind::Request
        | NotifyKind::NativePrompt
        | NotifyKind::Done
        | NotifyKind::UsageLimit => true,
        NotifyKind::ObservedRequest => false,
    }
}

/// Sons de fábrica, por plataforma.
///
/// No macOS os dois nomes vêm de `/System/Library/Sounds` e existem em toda
/// instalação — inventar um nome faz o aviso sair mudo, não faz o sistema cair.
/// Fora do macOS o default é não mexer: no Linux o nome é do tema de sons do
/// freedesktop e no Windows é outro conjunto, então chutar ali trocaria um som
/// certo por silêncio.
pub const fn default_sound(kind: NotifyKind) -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        match kind {
            NotifyKind::Request | NotifyKind::NativePrompt => Some("Ping"),
            NotifyKind::Done => Some("Glass"),
            // O mesmo som do pedido de propósito: o som carrega **urgência**, e
            // um agente esperando é igualmente urgente venha o sinal do hook ou
            // da tela. O que separa as duas espécies é o interruptor, não o
            // timbre — e quem quiser distinguir de ouvido troca este aqui.
            NotifyKind::ObservedRequest => Some("Ping"),
            // O som que ele tinha quando saía pela preferência de pedido.
            NotifyKind::UsageLimit => Some("Ping"),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = kind;
        None
    }
}

/// Os sons do macOS que as Configurações oferecem. O "▶ ouvir" só toca um
/// destes: o nome vira caminho fixo em `/System/Library/Sounds`, nunca um
/// caminho vindo de fora.
pub const MAC_SOUNDS: &[&str] = &["Ping", "Glass", "Submarine", "Hero", "Funk", "Blow"];

pub fn preview_sound_path(name: &str) -> Option<std::path::PathBuf> {
    MAC_SOUNDS
        .contains(&name)
        .then(|| std::path::PathBuf::from(format!("/System/Library/Sounds/{name}.aiff")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyPolicy {
    /// Falso silencia o aviso do sistema. O toast dentro do app continua: quem
    /// desligou o aviso pediu para não ser interrompido fora da janela, não para
    /// perder o evento.
    pub enabled: bool,
    /// `None` deixa o som a cargo do sistema.
    pub sound: Option<String>,
}

/// A política a partir do que está gravado.
///
/// Ausente é diferente de vazio, e a diferença importa: **ausente** é "nunca
/// escolhi", que cai no default de fábrica; **vazio** é "escolhi silêncio", que
/// precisa sobreviver — senão desligar o som seria impossível, porque a string
/// vazia voltaria a virar o default a cada leitura.
///
/// Valor irreconhecível cai no default **da espécie**, e não em "ligado". O
/// #268 justificava o fail-open incondicional assim: o pior caso é um aviso a
/// mais, e perder o aviso de um agente bloqueado é o dano maior. Para o palpite
/// o raciocínio inverte — um valor corrompido não pode ligar uma interrupção
/// que o usuário nunca habilitou. Cair no default serve aos dois: para
/// `Request` nada muda de observável, porque o default dela já é ligado.
pub fn resolve(
    kind: NotifyKind,
    enabled_raw: Option<&str>,
    sound_raw: Option<&str>,
) -> NotifyPolicy {
    let enabled = match enabled_raw {
        Some("on") | Some("true") | Some("1") => true,
        Some("off") | Some("false") | Some("0") => false,
        _ => default_enabled(kind),
    };
    let sound = match sound_raw {
        None => default_sound(kind).map(str::to_string),
        Some("") => None,
        Some(name) => Some(name.to_string()),
    };
    NotifyPolicy { enabled, sound }
}

/// Agente livre, fatia 5: o aviso de quando o agente pede algo. Diz só quem
/// pede e onde — a pergunta está no prompt do próprio agente, e é lá que se
/// responde. Nada aqui aprova coisa nenhuma.
pub fn asking_body(agent: &str, project: Option<&str>, branch: Option<&str>) -> String {
    let mut body = format!("O {agent} está pedindo algo");
    for part in [project, branch].into_iter().flatten() {
        if !part.is_empty() {
            body.push_str(" · ");
            body.push_str(part);
        }
    }
    body
}

/// Por quanto tempo o clique num aviso ainda leva à sessão dele.
pub const CLICK_TARGET_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// A sessão do último aviso do sistema mostrado com o TYBA fora de foco.
///
/// O plugin de notificação não avisa o clique no desktop; clicar no aviso só
/// traz o app para a frente. Então a primeira vez que a janela ganha foco
/// depois do aviso conta como o clique nele (uma vez só, e só dentro de
/// [`CLICK_TARGET_TTL`]): quem decide se há aonde ir é quem consome.
#[derive(Debug, Default)]
pub struct ClickTarget(parking_lot::Mutex<Option<(crate::session::SessionId, std::time::Instant)>>);

impl ClickTarget {
    /// Saiu um aviso da sessão `id` com a janela fora de foco.
    pub fn shown(&self, id: crate::session::SessionId, at: std::time::Instant) {
        *self.0.lock() = Some((id, at));
    }

    /// A janela ganhou foco: a sessão do aviso, se ainda vale. Esvazia sempre.
    pub fn take(&self, now: std::time::Instant) -> Option<crate::session::SessionId> {
        let (id, at) = self.0.lock().take()?;
        (now.saturating_duration_since(at) <= CLICK_TARGET_TTL).then_some(id)
    }
}

/// O alvo do clique do app (um só, como a janela).
pub fn click_target() -> &'static ClickTarget {
    static TARGET: std::sync::OnceLock<ClickTarget> = std::sync::OnceLock::new();
    TARGET.get_or_init(ClickTarget::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_target_is_the_last_notice_once_and_while_fresh() {
        use std::time::{Duration, Instant};
        let target = ClickTarget::default();
        let t0 = Instant::now();
        assert_eq!(target.take(t0), None);
        let (a, b) = (
            crate::session::SessionId::new_v4(),
            crate::session::SessionId::new_v4(),
        );
        target.shown(a, t0);
        target.shown(b, t0);
        assert_eq!(target.take(t0 + Duration::from_secs(5)), Some(b));
        // Uma vez só: o foco seguinte não volta à sessão.
        assert_eq!(target.take(t0 + Duration::from_secs(6)), None);
        // Velho: o foco já não é o clique no aviso, e esvazia igual.
        target.shown(a, t0);
        assert_eq!(
            target.take(t0 + CLICK_TARGET_TTL + Duration::from_secs(1)),
            None
        );
        assert_eq!(target.take(t0), None);
    }

    #[test]
    fn pedido_diz_quem_projeto_e_branch() {
        assert_eq!(
            asking_body("Claude", Some("muriki-api"), Some("feat/x")),
            "O Claude está pedindo algo · muriki-api · feat/x"
        );
        assert_eq!(
            asking_body("Claude", Some("notas"), None),
            "O Claude está pedindo algo · notas"
        );
        assert_eq!(
            asking_body("Claude", None, None),
            "O Claude está pedindo algo"
        );
        assert_eq!(
            asking_body("Codex", Some(""), Some("main")),
            "O Codex está pedindo algo · main"
        );
    }

    #[test]
    fn ouvir_so_toca_som_da_lista() {
        assert_eq!(
            preview_sound_path("Ping"),
            Some(std::path::PathBuf::from("/System/Library/Sounds/Ping.aiff"))
        );
        assert_eq!(preview_sound_path("../../etc/passwd"), None);
        assert_eq!(preview_sound_path(""), None);
    }

    #[test]
    fn sem_preferencia_gravada_o_aviso_sai_com_o_som_de_fabrica() {
        let policy = resolve(NotifyKind::Request, None, None);
        assert!(policy.enabled);
        assert_eq!(policy.sound.as_deref(), default_sound(NotifyKind::Request));
    }

    #[test]
    fn string_vazia_e_silencio_escolhido_e_nao_volta_para_o_default() {
        // O caso que a implementação ingênua erra: tratar `Some("")` como
        // ausente faria o default reaparecer, e o usuário não conseguiria
        // desligar o som de jeito nenhum.
        let policy = resolve(NotifyKind::Done, None, Some(""));
        assert_eq!(policy.sound, None);
    }

    #[test]
    fn nome_escolhido_ganha_do_default() {
        let policy = resolve(NotifyKind::Done, None, Some("Submarine"));
        assert_eq!(policy.sound.as_deref(), Some("Submarine"));
    }

    #[test]
    fn desligar_silencia_o_aviso_do_sistema() {
        assert!(!resolve(NotifyKind::Request, Some("off"), None).enabled);
        assert!(resolve(NotifyKind::Request, Some("on"), None).enabled);
    }

    /// Ausente é "nunca escolhi", e o default é **por espécie**.
    ///
    /// O que o hook declara nasce ligado; o que o TYBA deduz da tela, não. A
    /// guarda que autoriza o palpite a interromper (`notifies`) é escrita por
    /// nós, nos manifestos embutidos — nascer ligado deixaria o TYBA escolher
    /// por release quem tem licença de interromper a máquina do usuário.
    #[test]
    fn o_default_de_ligado_e_por_especie() {
        assert!(resolve(NotifyKind::Request, None, None).enabled);
        assert!(resolve(NotifyKind::Done, None, None).enabled);
        assert!(
            !resolve(NotifyKind::ObservedRequest, None, None).enabled,
            "o palpite nasceu interrompendo quem nunca pediu"
        );
    }

    /// E dá para optar: quem quer o palpite liga, e liga só ele.
    #[test]
    fn ligar_o_palpite_explicitamente_funciona() {
        assert!(resolve(NotifyKind::ObservedRequest, Some("on"), None).enabled);
    }

    /// Valor irreconhecível cai no default **da espécie**, e a prova precisa
    /// das duas direções.
    ///
    /// Com o fail-open incondicional do #268, a metade do `Request` passa e a
    /// do palpite não: um valor corrompido ligaria uma interrupção que o
    /// usuário nunca habilitou. Aqui o fail é para o lado que a espécie
    /// escolheu, que continua sendo aberto onde o dano de perder o aviso é
    /// maior do que o de um aviso a mais.
    #[test]
    fn valor_estranho_cai_no_default_da_especie() {
        assert!(resolve(NotifyKind::Request, Some("talvez"), None).enabled);
        assert!(resolve(NotifyKind::Done, Some("🙃"), None).enabled);
        assert!(
            !resolve(NotifyKind::ObservedRequest, Some("talvez"), None).enabled,
            "lixo no banco ligou o palpite"
        );
    }

    /// Espécies com interruptor próprio. `NativePrompt` fica de fora de
    /// propósito: divide as chaves de `Request` (ver
    /// `prompt_nativo_segue_a_preferencia_de_pedido`).
    const ESPECIES: [NotifyKind; 4] = [
        NotifyKind::Request,
        NotifyKind::Done,
        NotifyKind::ObservedRequest,
        NotifyKind::UsageLimit,
    ];

    #[test]
    fn as_chaves_das_especies_nao_colidem() {
        let mut chaves: Vec<&str> = ESPECIES
            .iter()
            .flat_map(|k| [k.enabled_key(), k.sound_key()])
            .collect();
        let total = chaves.len();
        chaves.sort_unstable();
        chaves.dedup();
        assert_eq!(chaves.len(), total, "duas espécies dividem a mesma chave");
        // Toda chave de preferência precisa do prefixo, ou `set_pref` recusa.
        for key in chaves {
            assert!(key.starts_with("pref."), "{key} sem o prefixo `pref.`");
        }
    }

    /// O ponto de o palpite ter espécie própria: as escolhas não se alcançam.
    ///
    /// O banco guarda as duas com valores **opostos** — o usuário desligou o
    /// pedido do hook e ligou o palpite —, e cada uma tem de ler a sua. O teste
    /// lê **pelas chaves**, como o `notify_native` faz, e não passando os
    /// valores na mão: é a leitura por chave que faz uma espécie alcançar a
    /// preferência da outra quando as chaves colidem.
    #[test]
    fn cada_especie_le_a_propria_preferencia() {
        let gravado = [
            (NotifyKind::Request.enabled_key(), "off"),
            (NotifyKind::ObservedRequest.enabled_key(), "on"),
        ];
        let leia = |kind: NotifyKind| {
            let bruto = gravado
                .iter()
                .find(|(chave, _)| *chave == kind.enabled_key())
                .map(|(_, valor)| *valor);
            resolve(kind, bruto, None)
        };

        assert!(!leia(NotifyKind::Request).enabled);
        assert!(
            leia(NotifyKind::ObservedRequest).enabled,
            "desligar o pedido do hook levou o palpite junto"
        );
        assert!(
            leia(NotifyKind::Done).enabled,
            "a conclusão foi arrastada por uma escolha que não era dela"
        );
    }

    /// O prompt nativo é pedido: mesma chave, mesmo default, mesmo som. Quem
    /// desligou o aviso de pedido não pode ser interrompido pelo prompt nativo.
    #[test]
    fn prompt_nativo_segue_a_preferencia_de_pedido() {
        assert_eq!(
            NotifyKind::NativePrompt.enabled_key(),
            NotifyKind::Request.enabled_key()
        );
        assert_eq!(
            NotifyKind::NativePrompt.sound_key(),
            NotifyKind::Request.sound_key()
        );
        assert_eq!(
            default_sound(NotifyKind::NativePrompt),
            default_sound(NotifyKind::Request)
        );
        assert!(resolve(NotifyKind::NativePrompt, None, None).enabled);
        assert!(!resolve(NotifyKind::NativePrompt, Some("off"), None).enabled);
        assert!(resolve(NotifyKind::NativePrompt, Some("talvez"), None).enabled);
    }

    /// O interruptor "O limite de uso está perto": nasce ligado, desliga só
    /// ele, e o pedido desligado não o leva junto.
    #[test]
    fn limite_de_uso_tem_interruptor_proprio() {
        assert_eq!(
            NotifyKind::UsageLimit.enabled_key(),
            "pref.notify.usage_limit.enabled"
        );
        assert_eq!(
            NotifyKind::UsageLimit.sound_key(),
            "pref.notify.usage_limit.sound"
        );
        assert!(resolve(NotifyKind::UsageLimit, None, None).enabled);
        assert!(!resolve(NotifyKind::UsageLimit, Some("off"), None).enabled);
        assert!(resolve(NotifyKind::UsageLimit, Some("talvez"), None).enabled);
        assert_eq!(
            default_sound(NotifyKind::UsageLimit),
            default_sound(NotifyKind::Request)
        );

        let gravado = [(NotifyKind::Request.enabled_key(), "off")];
        let leia = |kind: NotifyKind| {
            let bruto = gravado
                .iter()
                .find(|(chave, _)| *chave == kind.enabled_key())
                .map(|(_, valor)| *valor);
            resolve(kind, bruto, None)
        };
        assert!(!leia(NotifyKind::Request).enabled);
        assert!(
            leia(NotifyKind::UsageLimit).enabled,
            "desligar o pedido calou o aviso de limite"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn no_macos_pedido_e_conclusao_soam_diferente_de_fabrica() {
        // É o ponto da entrega: se os dois defaults empatarem, nada foi feito.
        assert_ne!(
            default_sound(NotifyKind::Request),
            default_sound(NotifyKind::Done)
        );
        assert!(default_sound(NotifyKind::Request).is_some());
    }
}
