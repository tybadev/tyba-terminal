//! O fio entre o app e o daemon: um quadro = cabeçalho JSON + corpo em bytes.
//!
//! `[u32 BE tamanho do cabeçalho][u32 BE tamanho do corpo][cabeçalho][corpo]`.
//! O corpo leva o que é byte de terminal (saída, entrada, o anel no `attach`)
//! sem passar por JSON nem base64; o resto vai no cabeçalho.

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};
use tyba_redact::{invisible, stacked_marks};
use uuid::Uuid;

/// Sobe quando um lado deixa de entender o outro. App e daemon de versões
/// diferentes não conversam: o `hello` recusa.
/// v3 (D4): o `seen` do `Attached` — um daemon v2 responderia sempre 0, e o
/// app regravaria como novo o que já tinha gravado.
/// v4 (D5): o `meta` do `Spawn` e do `PtyInfo` — um daemon v3 o jogaria fora,
/// e o app religado perderia o token do pane sem saber.
/// v5 (D5, fatia 2): o `sweep` do `Spawn` e do `PtyInfo` — um daemon v4
/// mataria só o grupo do líder de uma sessão do Orbit, e os jobs de fundo
/// do shell (cada um no próprio grupo) ficariam órfãos.
/// v6 (D5, fatia 3): o `attached` do `PtyInfo` — sem ele, o boot de uma
/// segunda instância (TYBA Dev de uso e build de teste da mesma versão do
/// app, no mesmo daemon) religaria ou mataria o PTY que a primeira está
/// usando.
/// v7 (R2, decisão 13): o `label` do `Spawn`/`PtyInfo` e o pedido `Label`,
/// que o app manda quando o nome da aba muda — um daemon v6 não decodifica
/// o pedido e derrubaria a conexão de controle com todas as abas dela.
/// v8 (SSH fase 2, bloco 3): o pedido `AgentEvent` (o hook do `claude` no
/// servidor) e o quadro `Agent` na conexão de dados — um app v7 não
/// decodifica o `Agent` e derrubaria a conexão de dados da aba.
/// v9 (S2 do registro de sessões): os pedidos `RegistryGet`,
/// `RegistryChange` e `RegistryReplace` e as respostas `Registry` e
/// `RegistryChanged` — um daemon v8 não decodifica o pedido e derrubaria a
/// conexão de controle. Ainda na v9 (S2b-2, antes de a v9 sair em versão
/// publicada): o pedido `RegistryWatch` e o evento `RegistryUpdated`. Um
/// daemon v9 anterior a eles não decodifica o `RegistryWatch` e fecha a
/// conexão — por isso o app o manda numa conexão própria, nunca na de
/// controle: o pior caso é ficar sem avisos.
/// v9 + relay (CLI remota, 2.2): o `relay` do `Spawn` e do `Attach`, o
/// pedido `Relay` (primeiro quadro, conexão própria, como o `AgentEvent`),
/// o `RelayReply` e as respostas `RelayAsk` e `Relayed` — SEM subir a
/// versão, porque a v9 já saiu na 2.1.2 e o `hello` do tailnet exige a
/// mesma. Os campos novos são `#[serde(default)]` e só vão no fio quando
/// `true`; as variantes novas só vão a quem pediu: o `RelayAsk` só a um
/// `Attach { relay: true }`, o `Relayed` só ao `Relay`. Um app ou portão
/// v9 de antes nunca as recebe, e um daemon v9 de antes fecha sem
/// responder o `Relay` que não decodifica (o `_cli` diz que não suporta).
/// A versão está no nome do socket, junto com a do app
/// (`daemon-v6-2.0.0.sock`; D6, e a do app no D7 (c)): versões diferentes
/// têm daemons diferentes, e o app fala com o de outra versão só
/// para listar e encerrar as sessões que seguem lá
/// (`previous`, no app). Por isso `Hello`, `List`, `Kill` e as respostas
/// `HelloOk`, `Ptys`, `Ok` e `Error` (com a recusa "protocolo do daemon é a
/// versão N") **nunca mudam de forma incompatível**: campo novo só com
/// `#[serde(default)]`.
pub const PROTOCOL_VERSION: u32 = 9;

/// O env inteiro de um shell de login cabe com folga; um cabeçalho maior que
/// isto é lixo ou ataque.
pub const MAX_HEADER_BYTES: u32 = 1024 * 1024;
/// Uma colagem grande ou o anel inteiro de um `attach`.
pub const MAX_BODY_BYTES: u32 = 4 * 1024 * 1024;
/// O nome da aba que o app grava no `spawn` (decisão 13 do R2).
pub const MAX_LABEL_BYTES: usize = 256;
/// Teto do quadro inteiro do `AgentEvent` (cabeçalho; o corpo tem de vir
/// vazio). Os cinco campos da decisão 8 cabem com folga; acima disso é lixo.
/// Como o `AgentEvent` só vem como primeiro quadro, o primeiro quadro de
/// toda conexão é lido com este teto (o `Hello` tem uns 20 bytes).
pub const MAX_AGENT_EVENT_BYTES: u32 = 8 * 1024;
/// O resumo do evento (decisão 8). O app ainda redige (bloco 7).
pub const MAX_AGENT_SUMMARY_BYTES: usize = 256;
/// `hook_event_name`, `notification_type` e `tool_name`: nomes curtos do
/// `claude` (`Notification`, `permission_prompt`, `mcp__srv__tool`).
pub const MAX_AGENT_NAME_BYTES: usize = 256;
/// Teto do cabeçalho do `Relay` (CLI remota; o corpo vem vazio). É o maior
/// primeiro quadro: o primeiro quadro de toda conexão é lido com ele, e o
/// `AgentEvent` segue com o teto dele ([`MAX_AGENT_EVENT_BYTES`]).
pub const MAX_RELAY_HEADER_BYTES: u32 = 16 * 1024;
/// Argumentos do `tyba` num `Relay`/`RelayAsk`.
pub const MAX_RELAY_ARGS: usize = 64;
/// Bytes de cada argumento.
pub const MAX_RELAY_ARG_BYTES: usize = 8 * 1024;
/// O stdout de um `RelayReply`/`Relayed`, no corpo.
pub const MAX_RELAY_STDOUT_BYTES: usize = 4 * 1024 * 1024;
/// O stderr de um `RelayReply`/`Relayed`, no cabeçalho.
pub const MAX_RELAY_STDERR_BYTES: usize = 4 * 1024;

/// Os tetos do `argv` de um `Relay`: até [`MAX_RELAY_ARGS`] argumentos de
/// até [`MAX_RELAY_ARG_BYTES`] cada, sem NUL. `Err` diz qual passou (nunca
/// o argumento: pode ter segredo).
pub fn check_relay_argv(argv: &[String]) -> Result<(), String> {
    if argv.len() > MAX_RELAY_ARGS {
        return Err(format!("more than {MAX_RELAY_ARGS} arguments"));
    }
    if argv.iter().any(|a| a.len() > MAX_RELAY_ARG_BYTES) {
        return Err(format!("argument longer than {MAX_RELAY_ARG_BYTES} bytes"));
    }
    if argv.iter().any(|a| a.contains('\0')) {
        return Err("argument contains NUL".into());
    }
    Ok(())
}

/// A resposta do TYBA a um `RelayAsk`: os tetos do stdout (corpo) e do
/// stderr.
pub fn check_relay_output(stdout: &[u8], stderr: &str) -> Result<(), String> {
    if stdout.len() > MAX_RELAY_STDOUT_BYTES {
        return Err("stdout too large".into());
    }
    if stderr.len() > MAX_RELAY_STDERR_BYTES {
        return Err("stderr too large".into());
    }
    Ok(())
}

/// O token da CLI remota (`TYBA_RELAY_TOKEN`), em hex: vai do `_cli` ao
/// daemon no `Relay`. O `Debug` não o mostra, para nunca cair num log
/// (princípio 10).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RelayToken(pub String);

impl std::fmt::Debug for RelayToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayToken(..)")
    }
}

/// O estado do agente que o hook do `claude` no servidor manda (SSH fase 2).
/// Lista FECHADA da decisão 8: campo desconhecido DENTRO do `event`
/// (`transcript_path`, `cwd`, `tool_input`, o payload cru) faz o quadro não
/// decodificar, e o daemon fecha sem responder. Campo desconhecido FORA do
/// `event` (ao lado de `op` e `v`) é aceito e descartado pelo serde. Nos
/// dois casos, nada além destes campos chega ao daemon nem sai dele. Nenhum campo diz de qual sessão é: quem
/// decide é o daemon, pela árvore de processos de quem conectou.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentEvent {
    pub hook_event_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Veio de um subagente (sim/não; nunca o id dele).
    #[serde(default)]
    pub subagent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Só no `Stop`: ficou Bash em background (`background_tasks` não
    /// vazio). Sim/não; nunca a lista. Ausente (daemon ou hook anteriores)
    /// é `false`, o comportamento de antes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_background_tasks: bool,
    /// Só no `Stop`: há cron/wakeup agendado (`session_crons` não vazio).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_session_crons: bool,
    /// Só no `Stop`: é a continuação forçada por um hook (`stop_hook_active`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop_hook_active: bool,
}

impl AgentEvent {
    /// Os tetos de cada campo; `Err` diz qual passou.
    pub fn check(&self) -> Result<(), String> {
        let name = |what: &str, v: Option<&str>| match v {
            Some(v) if v.len() > MAX_AGENT_NAME_BYTES => Err(format!("{what} grande demais")),
            _ => Ok(()),
        };
        if self.hook_event_name.is_empty() {
            return Err("hook_event_name vazio".into());
        }
        name("hook_event_name", Some(&self.hook_event_name))?;
        name("notification_type", self.notification_type.as_deref())?;
        name("tool_name", self.tool_name.as_deref())?;
        if self
            .summary
            .as_ref()
            .is_some_and(|s| s.len() > MAX_AGENT_SUMMARY_BYTES)
        {
            return Err("summary grande demais".into());
        }
        Ok(())
    }
}

/// O `label` que dá para guardar e mostrar: não vazio, até
/// [`MAX_LABEL_BYTES`], sem caractere de controle e sem os que mudam a ordem
/// ou somem na tela (bidi, largura zero, separador de linha, preenchedor em
/// branco) e sem pilha de marcas combinantes acima de
/// [`tyba_redact::MAX_MARKS`] (T8) — vai a uma lista na tela de outro app, e um nome que se desenha
/// diferente do que é engana quem escolhe a sessão. Fora disso, nenhum: o
/// nome é enfeite, nunca motivo de recusa. Vale nos dois lados: o daemon
/// confere o que recebe e o app, o que lê de um daemon de outra máquina.
pub fn clean_label(label: Option<String>) -> Option<String> {
    label.filter(|l| {
        !l.trim().is_empty()
            && l.len() <= MAX_LABEL_BYTES
            && !l.chars().any(|c| c.is_control() || invisible(c))
            && !stacked_marks(l)
    })
}

/// No env de um `Spawn`, diz que o PTY é o shell reserva do app
/// (`session::warm`), ainda sessão de ninguém. Até o primeiro `Label`, que o
/// app manda ao entregá-lo, ele fica fora do `List`, qualquer pedido de outro
/// processo sobre ele é recusado, e ele morre com a última conexão do app que
/// o criou. Nada muda no fio.
pub const RESERVE_ENV: &str = "TYBA_WARM_FIFO";

/// Pedido do app. `seq` volta na resposta; eventos (`Output`, `Exit`) não têm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Hello {
        v: u32,
    },
    /// O id vem do app (é o id da sessão): a aba volta com o mesmo id.
    /// `env` é o env COMPLETO do processo; o do daemon nunca vaza para ele.
    Spawn {
        seq: u64,
        id: Uuid,
        argv: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<String>,
        cols: u16,
        rows: u16,
        /// Guardado só em memória e devolvido no `List` (D5).
        #[serde(default)]
        meta: Option<Opaque>,
        #[serde(default)]
        sweep: Sweep,
        /// O nome da aba no app que criou (decisão 13 do R2, v7); o `Label`
        /// troca depois. Fora do formato, o daemon descarta.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// CLI remota (v9 + relay): o daemon gera um token só em memória e
        /// o põe em `TYBA_RELAY_TOKEN` no env do filho. Ausente é `false`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        relay: bool,
    },
    /// O nome da aba mudou (v7): troca o `label` guardado. `None` (ou fora
    /// do formato) apaga.
    Label {
        seq: u64,
        id: Uuid,
        #[serde(default)]
        label: Option<String>,
    },
    /// Os bytes vão no corpo.
    Write {
        seq: u64,
        id: Uuid,
    },
    Resize {
        seq: u64,
        id: Uuid,
        cols: u16,
        rows: u16,
    },
    /// Mata o grupo de processos inteiro e esquece o PTY.
    Kill {
        seq: u64,
        id: Uuid,
    },
    List {
        seq: u64,
    },
    /// Responde com o anel no corpo e passa a mandar `Output` deste PTY.
    /// `relay` (v9 + relay): este app responde à CLI remota deste PTY — o
    /// daemon pode lhe mandar `RelayAsk`. Ausente é `false`.
    Attach {
        seq: u64,
        id: Uuid,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        relay: bool,
    },
    /// O `Attach` só de leitura (T8; `tyba capture|wait -S`): o mesmo anel e
    /// a mesma saída, mas nada do que vai para a fila dele conta como visto
    /// (o `seen` do `Attached`): nem no `Detach`, nem na queda da conexão.
    Observe {
        seq: u64,
        id: Uuid,
    },
    /// `processed`: até onde (na posição absoluta do `start` do `Attached`) o
    /// app processou a saída — o resto volta como não visto no próximo
    /// `attach`. Sem ele, conta como visto tudo o que entrou na fila.
    Detach {
        seq: u64,
        id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        processed: Option<u64>,
    },
    Query {
        seq: u64,
        id: Uuid,
    },
    /// O hook do `claude` (v8): só como PRIMEIRO quadro de uma conexão
    /// própria, no lugar do `Hello` (por isso leva `v`), com o corpo vazio e
    /// até [`MAX_AGENT_EVENT_BYTES`]. O daemon responde `Ok`/`Error` com
    /// `seq` 0 e fecha; quadro malformado (grande demais, campo fora da
    /// lista, JSON inválido) ou que não chega inteiro no prazo do primeiro
    /// quadro fecha SEM resposta. A sessão sai da árvore de processos de
    /// quem conectou, nunca do pedido. Só no Linux.
    ///
    /// **Contrato de quem manda:** esperar o `Ok`/`Error` (com prazo curto)
    /// antes de sair. O daemon lê o `/proc` do processo depois de receber o
    /// quadro: quem manda e sai some do `/proc` antes disso, e o evento é
    /// recusado (sem ninguém para ver o erro). Vivo durante a subida pela
    /// árvore, o processo também segura o próprio pid: ele não pode ser
    /// reusado por outro no meio da busca.
    AgentEvent {
        v: u32,
        event: AgentEvent,
    },
    /// O registro de sessões (v9): responde `Registry` com o layout
    /// REDIGIDO (rótulos e títulos, como no disco) em JSON no corpo.
    RegistryGet {
        seq: u64,
    },
    /// Uma mutação do registro (v9): responde `RegistryChanged`. Com
    /// `expect` (S2b-2b, ainda v9: campo novo com `default`), só muda se o
    /// registro ainda é aquele — senão `Error` com o `Stale` e nada muda.
    RegistryChange {
        seq: u64,
        change: tyba_registry::Change,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<RegistryVersion>,
    },
    /// Troca o layout inteiro (v9): o layout em JSON no corpo. Sempre
    /// guardada: com `expect`, só troca se o registro ainda é aquele
    /// (`instance` e `generation` de um `Registry`/`RegistryChanged`); com
    /// `migrate` (a migração do SQLite do app), só no registro nunca
    /// gravado. Sem nenhum dos dois, ou com os dois, `Error` e nada muda.
    RegistryReplace {
        seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<RegistryVersion>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        migrate: bool,
    },
    /// Inscreve esta conexão nos avisos de mudança do registro (v9, S2b-2):
    /// responde `Ok` e, daí em diante, cada mudança aceita (`Change` ou
    /// `Replace`, de qualquer conexão deste daemon) chega como
    /// `RegistryUpdated` — só a versão; quem quer o layout pede `Get`. O
    /// app usa uma conexão só para isto. Daemon sem registro (o remoto)
    /// recusa com `Error`.
    RegistryWatch {
        seq: u64,
    },
    /// O `tyba` rodando dentro de um PTY (`tyba-ptyd _cli`, v9 + relay): só
    /// como PRIMEIRO quadro de uma conexão própria, no lugar do `Hello` (por
    /// isso leva `v`), com o corpo vazio e até [`MAX_RELAY_HEADER_BYTES`]. O
    /// PTY é o do `token`, nunca outro campo; o daemon pergunta ao app que
    /// se ligou por último com `relay` e responde `Relayed` (ou `Error`) com
    /// `seq` 0 e fecha.
    Relay {
        v: u32,
        token: RelayToken,
        argv: Vec<String>,
    },
    /// A resposta do app a um `RelayAsk` (v9 + relay), na conexão que o
    /// recebeu: o stdout no corpo (até [`MAX_RELAY_STDOUT_BYTES`]), o stderr
    /// até [`MAX_RELAY_STDERR_BYTES`]. Responde `Ok`, ou `Error` se o `rid`
    /// não é desta conexão ou já foi usado.
    RelayReply {
        seq: u64,
        rid: String,
        code: i32,
        stderr: String,
    },
}

/// Qual estado do registro: `instance` é a do arquivo (nasce na primeira
/// gravação e só muda se o arquivo recomeça), `generation` sobe a cada
/// gravação — de qualquer daemon na mesma pasta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryVersion {
    pub instance: Uuid,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyInfo {
    pub id: Uuid,
    pub pid: Option<u32>,
    pub cols: u16,
    pub rows: u16,
    /// `None` enquanto vive; `Some(código)` depois que o processo saiu (o
    /// código é `None` quando o sistema não contou).
    ///
    /// No fio o `exited` segue o formato de sempre (`null` no vivo e no
    /// saído sem código); quem distingue os dois é o `exited_without_code`
    /// de [`exited_wire`]. O deserialize já devolve o valor reconstruído:
    /// nenhum leitor precisa saber da regra.
    #[serde(flatten, with = "exited_wire")]
    pub exited: Option<Option<i32>>,
    /// O que o app pediu para guardar no `spawn` (D5).
    #[serde(default)]
    pub meta: Option<Opaque>,
    /// Como o PTY nasceu (v5): o app religado sabe que a sessão é do Orbit.
    #[serde(default)]
    pub sweep: Sweep,
    /// Algum app está ligado à saída dele agora (v6): é de outra instância
    /// viva, e o boot não o religa nem o mata.
    #[serde(default)]
    pub attached: bool,
    /// O nome que o app que criou gravou no `spawn` (decisão 13 do R2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// O `exited` do [`PtyInfo`] e do [`Reply::Attached`] no fio: sai `null` no
/// vivo e no saído sem código, como sempre saiu; o `exited_without_code` (só
/// presente quando `true`) marca o segundo caso. Um daemon v8 anterior a ele
/// (ou um v7) omite o campo e é lido como antes (`null` é vivo); um app
/// anterior a ele ignora o campo, porque nem o `PtyInfo` nem o `Reply` têm
/// `deny_unknown_fields`.
mod exited_wire {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Wire {
        exited: Option<i32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        exited_without_code: bool,
    }

    pub fn serialize<S: Serializer>(exited: &Option<Option<i32>>, s: S) -> Result<S::Ok, S::Error> {
        Wire {
            exited: exited.flatten(),
            exited_without_code: *exited == Some(None),
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<i32>>, D::Error> {
        let w = Wire::deserialize(d)?;
        Ok(match (w.exited, w.exited_without_code) {
            (Some(code), _) => Some(Some(code)),
            (None, true) => Some(None),
            (None, false) => None,
        })
    }
}

/// Quando o daemon varre a sessão POSIX inteira do líder, e não só o grupo
/// dele (D5, fatia 2). É a sessão do Orbit (`PtyPool::set_ephemeral` no app):
/// cada job do shell interativo tem grupo próprio e escaparia do `killpg`.
/// Quem varre é o daemon porque ele é o pai: só o pai sabe, sem colher, se o
/// líder ainda é o processo que ele abriu — e então o SID é mesmo dele.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sweep {
    /// A grade: `killpg` do líder.
    #[default]
    Never,
    /// No kill (Fechar, apagar, ■).
    OnKill,
    /// No kill e quando o líder sai sozinho: o nó Terminal, cujo `exit`
    /// deixaria o job de fundo órfão com a porta presa.
    OnKillAndExit,
}

/// Um metadado do app por PTY que o daemon guarda sem ler: hoje, o
/// `TYBA_PANE_TOKEN` do pane (D5), que o app religado precisa reconhecer.
/// Vive só na memória do daemon e volta só pelo socket ao app; o `Debug` não
/// o mostra, para nunca cair num log (princípio 10).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Opaque(pub String);

impl std::fmt::Debug for Opaque {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opaque(..)")
    }
}

/// O que o daemon manda.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "msg", rename_all = "snake_case")]
pub enum Reply {
    HelloOk {
        v: u32,
        pid: u32,
    },
    Ok {
        seq: u64,
    },
    Spawned {
        seq: u64,
        pid: Option<u32>,
    },
    Ptys {
        seq: u64,
        ptys: Vec<PtyInfo>,
    },
    /// O anel vai no corpo. Se o processo já saiu, `exited` diz com que código.
    /// `seen`: quantos bytes do começo do anel já tinham sido entregues a um
    /// app que desligou (D4) — quem religa os reprocessa sem gravar nem
    /// avisar de novo. Veio com a v3; o padrão é só para ler o quadro.
    /// `lost`: bytes que nenhum app recebeu e já saíram do anel (transbordou
    /// com o app fechado) — quem religa marca o buraco no `log.txt` do nó
    /// (D5). O padrão (0) é o daemon de antes, que não diz.
    /// `start`: a posição absoluta (bytes que o PTY escreveu desde que
    /// nasceu) do primeiro byte do anel — a base do `processed` do `Detach`.
    /// `None` é o daemon de antes.
    /// O `exited` vai no fio como o do [`PtyInfo`] (ver [`exited_wire`]).
    Attached {
        seq: u64,
        id: Uuid,
        #[serde(flatten, with = "exited_wire")]
        exited: Option<Option<i32>>,
        #[serde(default)]
        seen: u64,
        #[serde(default)]
        lost: u64,
        #[serde(default)]
        start: Option<u64>,
    },
    State {
        seq: u64,
        foreground_group: Option<u32>,
        line_echo: Option<bool>,
    },
    Error {
        seq: u64,
        message: String,
    },
    /// O `spawn` falhou com um processo neste id — já existia, ou nasceu e
    /// foi morto. Diferente do `Error`, quem pediu NÃO deve subir o comando
    /// em outro lugar: ele pode ter rodado (v2).
    SpawnAborted {
        seq: u64,
        message: String,
    },
    /// Evento: bytes novos do PTY, no corpo.
    Output {
        id: Uuid,
    },
    /// Evento: o processo saiu.
    Exit {
        id: Uuid,
        code: Option<i32>,
    },
    /// Evento (v8), fora de banda na conexão de dados: o último estado do
    /// agente deste PTY. Vai a quem está ligado e, no `attach`, logo depois
    /// do `Attached` (decisão 7). Aviso, nunca ação.
    /// `replay`: `true` é o estado guardado, entregue no `attach` (já
    /// aconteceu: atualiza a tela, não notifica); `false` é um evento ao
    /// vivo.
    Agent {
        id: Uuid,
        event: AgentEvent,
        #[serde(default)]
        replay: bool,
    },
    /// O registro (v9), em JSON no corpo, redigido.
    Registry {
        seq: u64,
        version: RegistryVersion,
    },
    /// A mutação ou a troca entrou (v9). `outcome` só tem ids.
    RegistryChanged {
        seq: u64,
        version: RegistryVersion,
        outcome: tyba_registry::Outcome,
    },
    /// Evento (v9, S2b-2), a quem pediu `RegistryWatch`: o registro mudou e
    /// está nesta versão. Sem layout e sem texto: quem quer, pede `Get`.
    RegistryUpdated {
        version: RegistryVersion,
    },
    /// Evento (v9 + relay), na conexão de dados de quem se ligou com
    /// `Attach { relay: true }`: o `tyba` dentro do PTY `id` pediu `argv`.
    /// O app responde com `RelayReply` e o mesmo `rid` (uso único).
    RelayAsk {
        id: Uuid,
        rid: String,
        argv: Vec<String>,
    },
    /// A resposta a um `Relay` (v9 + relay): o stdout no corpo; sai o `code`.
    Relayed {
        code: i32,
        stderr: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame<T> {
    pub header: T,
    pub body: Vec<u8>,
}

impl<T> Frame<T> {
    pub fn new(header: T) -> Self {
        Frame {
            header,
            body: Vec::new(),
        }
    }

    pub fn with_body(header: T, body: Vec<u8>) -> Self {
        Frame { header, body }
    }
}

fn invalid(what: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, what.into())
}

pub fn write_frame<T: Serialize>(out: &mut impl Write, frame: &Frame<T>) -> std::io::Result<()> {
    let header = serde_json::to_vec(&frame.header).map_err(|e| invalid(e.to_string()))?;
    let header_len = u32::try_from(header.len())
        .ok()
        .filter(|n| *n <= MAX_HEADER_BYTES)
        .ok_or_else(|| invalid("cabeçalho grande demais"))?;
    let body_len = u32::try_from(frame.body.len())
        .ok()
        .filter(|n| *n <= MAX_BODY_BYTES)
        .ok_or_else(|| invalid("corpo grande demais"))?;
    let mut buf = Vec::with_capacity(8 + header.len() + frame.body.len());
    buf.extend_from_slice(&header_len.to_be_bytes());
    buf.extend_from_slice(&body_len.to_be_bytes());
    buf.extend_from_slice(&header);
    buf.extend_from_slice(&frame.body);
    out.write_all(&buf)?;
    out.flush()
}

/// `Ok(None)` no fim limpo do fluxo (o outro lado fechou entre quadros).
pub fn read_frame<T: for<'de> Deserialize<'de>>(
    input: &mut impl Read,
) -> std::io::Result<Option<Frame<T>>> {
    read_frame_within(input, MAX_HEADER_BYTES, MAX_BODY_BYTES)
}

/// [`read_frame`] com tetos menores: o tamanho é conferido antes de ler (e
/// de alocar) o cabeçalho e o corpo.
pub fn read_frame_within<T: for<'de> Deserialize<'de>>(
    input: &mut impl Read,
    max_header: u32,
    max_body: u32,
) -> std::io::Result<Option<Frame<T>>> {
    Ok(read_frame_sized(input, max_header, max_body)?.map(|(frame, _)| frame))
}

/// [`read_frame_within`] que diz também o tamanho do cabeçalho: o primeiro
/// quadro é lido com o teto do maior (`Relay`) e cada pedido confere o seu.
pub fn read_frame_sized<T: for<'de> Deserialize<'de>>(
    input: &mut impl Read,
    max_header: u32,
    max_body: u32,
) -> std::io::Result<Option<(Frame<T>, u32)>> {
    let mut lens = [0u8; 8];
    match input.read_exact(&mut lens[..1]) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    input.read_exact(&mut lens[1..])?;
    let header_len = u32::from_be_bytes([lens[0], lens[1], lens[2], lens[3]]);
    let body_len = u32::from_be_bytes([lens[4], lens[5], lens[6], lens[7]]);
    if header_len > max_header.min(MAX_HEADER_BYTES) {
        return Err(invalid("cabeçalho grande demais"));
    }
    if body_len > max_body.min(MAX_BODY_BYTES) {
        return Err(invalid("corpo grande demais"));
    }
    let mut header = vec![0u8; header_len as usize];
    input.read_exact(&mut header)?;
    let mut body = vec![0u8; body_len as usize];
    input.read_exact(&mut body)?;
    let header = serde_json::from_slice(&header).map_err(|e| invalid(e.to_string()))?;
    Ok(Some((Frame { header, body }, header_len)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gate do T8b, S2: o nome de sessão (que o par manda no `Spawn` e no
    /// `Label`) com pilha de marcas não é guardado; o birmanês real é.
    #[test]
    fn a_session_label_with_stacked_marks_is_dropped() {
        let zalgo = format!("api{}", "\u{0301}".repeat(tyba_redact::MAX_MARKS + 1));
        assert_eq!(clean_label(Some(zalgo)), None);
        let real = "api \u{101C}\u{103B}\u{103E}\u{1031}\u{102C}\u{1037}".to_string();
        assert_eq!(clean_label(Some(real.clone())), Some(real));
    }

    fn info(exited: Option<Option<i32>>) -> PtyInfo {
        PtyInfo {
            id: Uuid::from_u128(1),
            pid: None,
            cols: 80,
            rows: 24,
            exited,
            meta: None,
            sweep: Sweep::default(),
            attached: false,
            label: None,
        }
    }

    /// Vivo, saído sem código e saído com código vão e voltam iguais. O
    /// `exited` sai no formato de sempre; só o sem código leva o campo novo.
    #[test]
    fn exited_round_trips_alive_no_code_and_code() {
        for (exited, field, flag) in [
            (None, "\"exited\":null", false),
            (Some(None), "\"exited\":null", true),
            (Some(Some(-9)), "\"exited\":-9", false),
        ] {
            let json = serde_json::to_string(&info(exited)).unwrap();
            assert!(json.contains(field), "{json}");
            assert_eq!(
                json.contains("\"exited_without_code\":true"),
                flag,
                "{json}"
            );
            let back: PtyInfo = serde_json::from_str(&json).unwrap();
            assert_eq!(back.exited, exited, "{json}");
        }
    }

    /// Um daemon v8 de antes do `exited_without_code` (ou um v7) manda
    /// `"exited": null` no vivo, sem o campo: é lido como vivo.
    #[test]
    fn exited_null_without_the_flag_is_alive() {
        let json = r#"{"id":"00000000-0000-0000-0000-000000000001","pid":1,"cols":80,"rows":24,"exited":null,"sweep":"never","attached":false}"#;
        let read: PtyInfo = serde_json::from_str(json).unwrap();
        assert_eq!(read.exited, None);
    }

    /// Um app de antes do campo novo lê o `PtyInfo` com o formato antigo
    /// (sem `deny_unknown_fields`): o JSON novo decodifica, e o sem código
    /// aparece como o `null` que ele sempre viu.
    #[test]
    fn an_app_without_the_flag_still_decodes_the_new_json() {
        #[derive(Deserialize)]
        struct OldPtyInfo {
            #[allow(dead_code)]
            id: Uuid,
            exited: Option<Option<i32>>,
            #[serde(default)]
            #[allow(dead_code)]
            attached: bool,
        }
        for (exited, old) in [
            (None, None),
            (Some(None), None),
            (Some(Some(3)), Some(Some(3))),
        ] {
            let json = serde_json::to_string(&info(exited)).unwrap();
            let read: OldPtyInfo = serde_json::from_str(&json).unwrap();
            assert_eq!(read.exited, old, "{json}");
        }
    }

    fn attached(exited: Option<Option<i32>>) -> Reply {
        Reply::Attached {
            seq: 1,
            id: Uuid::from_u128(1),
            exited,
            seen: 0,
            lost: 0,
            start: Some(0),
        }
    }

    /// O `Attached` segue a regra do `PtyInfo`: vivo, saído sem código e
    /// saído com código vão e voltam iguais, e só o sem código leva o campo.
    #[test]
    fn attached_exited_round_trips_alive_no_code_and_code() {
        for (exited, field, flag) in [
            (None, "\"exited\":null", false),
            (Some(None), "\"exited\":null", true),
            (Some(Some(-9)), "\"exited\":-9", false),
        ] {
            let json = serde_json::to_string(&attached(exited)).unwrap();
            assert!(json.contains(field), "{json}");
            assert_eq!(
                json.contains("\"exited_without_code\":true"),
                flag,
                "{json}"
            );
            let back: Reply = serde_json::from_str(&json).unwrap();
            assert_eq!(back, attached(exited), "{json}");
        }
    }

    /// Um daemon de antes do campo manda o `Attached` sem ele (e um bem
    /// antigo, sem `seen`/`lost`/`start`): lê-se como antes — `null` é vivo.
    #[test]
    fn attached_without_the_flag_reads_as_before() {
        for (json, exited) in [
            (
                r#"{"msg":"attached","seq":1,"id":"00000000-0000-0000-0000-000000000001","exited":null,"seen":0,"lost":0,"start":0}"#,
                None,
            ),
            (
                r#"{"msg":"attached","seq":1,"id":"00000000-0000-0000-0000-000000000001","exited":7}"#,
                Some(Some(7)),
            ),
            (
                r#"{"msg":"attached","seq":1,"id":"00000000-0000-0000-0000-000000000001","exited":null}"#,
                None,
            ),
        ] {
            match serde_json::from_str::<Reply>(json).unwrap() {
                Reply::Attached { exited: read, .. } => assert_eq!(read, exited, "{json}"),
                other => panic!("{other:?}"),
            }
        }
    }

    /// Um app de antes do campo lê o `Attached` com o `exited` antigo: o
    /// JSON novo decodifica, e o sem código aparece como o `null` de sempre.
    #[test]
    fn an_app_without_the_flag_still_decodes_the_new_attached() {
        #[derive(Deserialize)]
        #[serde(tag = "msg", rename_all = "snake_case")]
        enum OldReply {
            Attached {
                #[allow(dead_code)]
                seq: u64,
                exited: Option<Option<i32>>,
            },
        }
        for (exited, old) in [
            (None, None),
            (Some(None), None),
            (Some(Some(3)), Some(Some(3))),
        ] {
            let json = serde_json::to_string(&attached(exited)).unwrap();
            let OldReply::Attached { exited: read, .. } = serde_json::from_str(&json).unwrap();
            assert_eq!(read, old, "{json}");
        }
    }

    /// v9 + relay: os pedidos e respostas novos vão e voltam iguais.
    #[test]
    fn relay_frames_round_trip() {
        let id = Uuid::from_u128(7);
        for r in [
            Request::Spawn {
                seq: 1,
                id,
                argv: vec!["/bin/sh".into()],
                env: vec![],
                cwd: None,
                cols: 80,
                rows: 24,
                meta: None,
                sweep: Sweep::Never,
                label: None,
                relay: true,
            },
            Request::Attach {
                seq: 2,
                id,
                relay: true,
            },
            Request::Relay {
                v: PROTOCOL_VERSION,
                token: RelayToken("ab".repeat(32)),
                argv: vec!["pane".into(), "ls".into()],
            },
            Request::RelayReply {
                seq: 3,
                rid: "00".repeat(16),
                code: 2,
                stderr: "x".into(),
            },
        ] {
            let json = serde_json::to_string(&r).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), r, "{json}");
        }
        for r in [
            Reply::RelayAsk {
                id,
                rid: "00".repeat(16),
                argv: vec!["pane".into()],
            },
            Reply::Relayed {
                code: 0,
                stderr: String::new(),
            },
        ] {
            let json = serde_json::to_string(&r).unwrap();
            assert_eq!(serde_json::from_str::<Reply>(&json).unwrap(), r, "{json}");
        }
    }

    /// O JSON de antes (sem `relay`) decodifica com `relay: false`, e o
    /// `relay: false` sai no fio igual ao de antes: um daemon ou portão v9
    /// anterior vê o mesmo quadro de sempre.
    #[test]
    fn old_spawn_and_attach_json_decode_without_relay() {
        let attach = r#"{"op":"attach","seq":1,"id":"00000000-0000-0000-0000-000000000001"}"#;
        assert_eq!(
            serde_json::from_str::<Request>(attach).unwrap(),
            Request::Attach {
                seq: 1,
                id: Uuid::from_u128(1),
                relay: false
            }
        );
        let spawn = r#"{"op":"spawn","seq":1,"id":"00000000-0000-0000-0000-000000000001","argv":["sh"],"env":[],"cwd":null,"cols":80,"rows":24}"#;
        match serde_json::from_str::<Request>(spawn).unwrap() {
            Request::Spawn { relay, .. } => assert!(!relay),
            other => panic!("{other:?}"),
        }
        let out = serde_json::to_string(&Request::Attach {
            seq: 1,
            id: Uuid::from_u128(1),
            relay: false,
        })
        .unwrap();
        assert_eq!(out, attach);
    }

    /// O token nunca aparece no `Debug` (log).
    #[test]
    fn the_relay_token_is_hidden_from_debug() {
        let r = Request::Relay {
            v: PROTOCOL_VERSION,
            token: RelayToken("segredo-sintetico".into()),
            argv: vec![],
        };
        assert!(!format!("{r:?}").contains("segredo-sintetico"));
    }

    #[test]
    fn relay_caps_are_enforced() {
        assert!(check_relay_argv(&["pane".into(), "ls".into()]).is_ok());
        assert!(check_relay_argv(&vec!["a".into(); MAX_RELAY_ARGS]).is_ok());
        assert!(check_relay_argv(&vec!["a".into(); MAX_RELAY_ARGS + 1]).is_err());
        assert!(check_relay_argv(&["a".repeat(MAX_RELAY_ARG_BYTES)]).is_ok());
        assert!(check_relay_argv(&["a".repeat(MAX_RELAY_ARG_BYTES + 1)]).is_err());
        assert!(check_relay_argv(&["a\0b".into()]).is_err());
        assert!(check_relay_output(&vec![0; MAX_RELAY_STDOUT_BYTES], "").is_ok());
        assert!(check_relay_output(&vec![0; MAX_RELAY_STDOUT_BYTES + 1], "").is_err());
        assert!(check_relay_output(b"", &"e".repeat(MAX_RELAY_STDERR_BYTES + 1)).is_err());
        // O cabeçalho acima do teto é recusado antes de ler.
        let big = Request::Relay {
            v: PROTOCOL_VERSION,
            token: RelayToken("ab".repeat(32)),
            argv: vec!["a".repeat(MAX_RELAY_HEADER_BYTES as usize)],
        };
        let mut wire = Vec::new();
        write_frame(&mut wire, &Frame::new(big)).unwrap();
        let read = read_frame_within::<Request>(&mut wire.as_slice(), MAX_RELAY_HEADER_BYTES, 0);
        assert!(read.is_err());
    }
}
