# Flowlist — auditoria de disco (2026-12-13)

Auditoria **read-only** pedida pela orquestração da Muse (task
`flowlist-disco-auditoria`) para o Marcos decidir a limpeza com segurança.
Nada foi apagado, movido, staged, commitado ou enviado. Nenhum segredo ou
`.env` foi lido. O único arquivo novo criado por esta auditoria é este
`ESTADO-FLOWLIST-DISCO-2026-12-13.md`. O repo Catalogo LXDR (que se baseia
no Flowlist) **não** foi tocado — é outro repositório, fora do escopo.

## Resumo executivo

- O Flowlist ocupa **8,7 GiB** no disco, dos quais **8,6 GiB são `target/`**
  (artefatos de build do Cargo, 100% ignorados pelo Git, 0 arquivos
  rastreados). Apagar `target/` é seguro do ponto de vista de versionamento:
  não se perde código, só tempo de reconstrução.
- Liberação estimada com `cargo clean`: **≈ 8,6 GiB**, levando o espaço
  livre do Mac de **6,4 GiB para ≈ 15,0 GiB**. Isso **não** cumpre a meta
  de 40 GB livres: faltarão ≈ 25 GiB, que precisam vir de outros projetos
  em `~/projetos` (fora do escopo desta auditoria).
- O custo de reconstruir **não foi medido** (ver §5): por contrato, nenhum
  `cargo check/build/clean` foi executado. Há fatores que tornam o rebuild
  caro (LTO no release, `opt-level = 1` em todas as deps no dev, sem
  `sccache`), mas as fontes das deps estão cacheadas localmente
  (`~/.cargo/registry` 494 MiB + `vendor/gpui`), então um rebuild
  `--offline --locked` é provável, sem rede.
- O app empacotado atual (`dist/Flowlist.app`, 21 MiB, + `.dmg`/`.zip` da
  0.14.3) fica **fora** de `target/` e **não** é afetado por `cargo clean`.

## 1. Estado do repositório Git

Evidência (`git status` completo, antes da auditoria):

```
On branch main
Your branch is up to date with 'origin/main'.
nothing to commit, working tree clean
```

| Item | Valor |
|---|---|
| Branch atual | `main` (sincronizada com `origin/main`) |
| Último commit | `18dccdfda1eb5a72ca167ef93bdce80d61b97203` — 2026-12-11 10:47:52 −0300 — "Release 0.14.3" |
| Arquivos rastreados (total) | 447 (`git ls-files \| wc -l`) |
| Arquivos rastreados em `target/` | **0** (`git ls-files target \| wc -l`) |
| Itens ignorados (`git status --ignored`) | apenas `dist/` e `target/` |

Working tree limpa: não há trabalho não commitado em risco.

## 2. Disco do Mac no momento da medição

Evidência (`df -h`, 2026-12-13 ~10:39 −0300):

```
/dev/disk3s5   228Gi   176Gi   6.4Gi   97%   /System/Volumes/Data
```

Nota: o contexto validado pela Muse indicava 7,6 GiB livres (96%);
no momento desta auditoria são **6,4 GiB livres (97%)** — o disco seguiu
enchendo. Os valores acima são os medidos agora.

## 3. Tamanhos — onde está o espaço no Flowlist

Evidência: `du -sh .` = **8,7G**; `du -d 1` ordenado (maior → menor):

| Pasta | Tamanho | Observação |
|---|---|---|
| `target/` | **8,6G** (9.024.288 KiB) | artefatos Cargo — ver §4 |
| `dist/` | 98M | empacotado, ignorado pelo Git — ver abaixo |
| `.git/` | 15M | histórico |
| `crates/` | 3,9M | código-fonte (2 crates) |
| `vendor/` | 3,1M | `gpui` patcheado localmente (`[patch.crates-io]`) |
| `docs/` | 2,6M | |
| `android/` | 1,4M | |
| `assets/` | 1,1M | |
| `scripts/` | 348K | |

Não há `node_modules`, `.venv`, `.gradle` ou outros consumidores pesados
na raiz: `target/` responde por ~99% do repositório.

### 3.1 `target/` por perfil e subpasta

Medição reconciliada com `du -sk` (blocos de 1 KiB), repetida com o mesmo
resultado nas duas leituras dos totais:

| Caminho | Tamanho | Conteúdo |
|---|---|---|
| `target/` (total) | **8,6G** | |
| `target/debug/` | 7,1G (7.490.612 KiB) | perfil dev |
| `target/release/` | 1,5G (1.533.660 KiB) | perfil release |
| `target/tmp/` | 0B | |

Dentro de `target/debug/` (soma confere com o total: 5.315.228 +
2.040.156 + ~135 MiB de binários no topo ≈ 7.490.612 KiB):

| Subpasta | Tamanho |
|---|---|
| `target/debug/build/` | 5,1G (451 pacotes com script de build; maiores: `flowlist-core` 1,1G, `flowlist` 989M, `gpui` 416M, `naga` 162M) |
| `target/debug/incremental/` | 1,9G (62 sessões incrementais) |
| `target/debug/flowlist` (binário) | 58M |
| `target/debug/libflowlist_core.rlib` | 74M |

Dentro de `target/release/`:

| Subpasta | Tamanho |
|---|---|
| `target/release/build/` | 1,4G (451 pacotes) |
| `target/release/incremental/` | 0B (vazio; release não usa incremental) |
| `target/release/flowlist` (binário) | 20M |

Detalhe de causa: o `Cargo.toml` raiz declara
`[profile.dev.package."*"] opt-level = 1` — **todas** as dependências são
compiladas otimizadas no perfil dev, o que explica o `debug/` desproporcional
(7,1G). E `[profile.release] lto = "thin"` + `strip = "symbols"` tornam o
rebuild release mais lento.

### 3.2 `dist/` (98M, ignorado pelo Git)

| Item | Tamanho |
|---|---|
| `dist/Flowlist.app` (0.14.3, atual) | 21M |
| `dist/Flowlist-0.14.2-backup.app` | 21M |
| `dist/Flowlist-0.14.1-backup.app` | 20M |
| `dist/Flowlist-0.14.3.dmg` / `.zip` | 9,5M / 8,7M |
| `dist/Flowlist-0.14.2.dmg` / `.zip` | 9,5M / 8,7M |

`dist/` é gerado por `scripts/package.sh` (`cargo build --release --locked`
+ cópia de `target/release/flowlist` para o bundle) e é regenerável. Os dois
`.app` de backup antigos somam só ~41M — irrelevantes para a meta, mas são
candidatos óbvios a descarte separado (decisão do Marcos, não desta auditoria).

## 4. `target/` está fora do Git? Sim — evidência tripla

`.gitignore` (completa, 5 linhas):

```
1: /target
2: .DS_Store
3: *.swp
4: *.tmp
5: /dist
```

1. `git check-ignore -v target` →
   `.gitignore:1:/target	target` (exit 0)
2. `git check-ignore -v target/debug` →
   `.gitignore:1:/target	target/debug` (exit 0); idem para um arquivo
   interno amostrado (`target/.rustc_info.json`).
3. `git ls-files target | wc -l` → **0** (de 447 arquivos rastreados).

Conclusão: apagar `target/` não remove nada versionado, não suja o
`git status` e não afeta nenhum commit.

## 5. Idade do cache e custo de reconstruir

**O que foi medido (timestamps):**

- Arquivo mais recente em `target/`: **2026-12-11 10:49:22**
  (`target/release/flowlist.d` e fingerprints do release; varredura
  `find`+`stat` parcial concluída antes de ser interrompida por lentidão,
  confirmada por `stat` nos binários: `target/release/flowlist`
  2026-12-11 10:49:21, 21.467.096 bytes; `target/debug/flowlist`
  2026-12-11 10:46:33, 61.325.736 bytes).
- Ou seja: o cache tem **~2 dias** e corresponde exatamente ao commit
  "Release 0.14.3" (2026-12-11 10:47). É um cache quente e íntegro — mas
  quente apenas auxilia builds incrementais; um `cargo clean` o descarta
  por inteiro.
- Hoje: 2026-12-13. Toolchain: `cargo 1.100.1`, `rustc 1.100.1`.
  Workspace: 2 crates locais (`crates/flowlist`, `crates/flowlist-core`),
  `Cargo.lock` com 7.566 linhas / 743 entradas `name =`.
  Sem `.cargo/config`, sem `sccache`, sem `CARGO_TARGET_DIR` — `target/`
  é o único cache de compilação.
- Fontes de dependências **fora** de `target/`: `~/.cargo/registry` com
  494M cacheados e `vendor/gpui` (patch local). Um rebuild não-sujo de
  fontes é provável sem rede; o tempo, não.

**O que NÃO foi executado, de propósito:** nenhum
`cargo check`/`cargo build` foi rodado para cronometrar o rebuild. Motivos:
(1) o contrato desta auditoria só permite se o cache estiver quente, sem
rede e rápido — um build escreveria em `target/` (alterando a evidência e
ocupando o disco crítico) e, num workspace GPUI com LTO/`opt-level = 1`
em todas as deps, tende a levar de minutos a dezenas de minutos;
(2) medir exigiria gastar o pouco espaço livre que se quer recuperar.
Portanto o custo de reconstrução é **não medido**. Estimativa qualitativa
conservadora, para o Marcos ponderar:

- `cargo check` (dev, frio, offline): provavelmente minutos; sem baseline
  medido — trate como desconhecido até cronometrar uma vez com folga de disco.
- `cargo build --release --locked` (com LTO thin, frio): o mais caro —
  planeje janela longa (dezenas de minutos) e espaço temporário de linkagem
  da ordem do próprio `target/release`.
- Risco prático num disco a 97%: reconstruir **antes** de liberar espaço em
  outros projetos pode falhar no meio por falta de espaço. A ordem segura é
  liberar primeiro, reconstruir depois (ou reconstruir em outro momento com
  folga).

## 6. Quanto libera apagar `target/` — cenários

| Cenário | Libera | Livre depois (≈) | Mantém |
|---|---|---|---|
| **A. `cargo clean` (total)** | **8,6 GiB** | 6,4 → **≈15,0 GiB** | fontes, `dist/`, registry |
| B. `cargo clean --profile dev` | 7,1 GiB | 6,4 → ≈13,5 GiB | `target/release/` (1,5G) p/ `package.sh` rápido |
| C. Só `dist/*-backup.app` antigos | ~41M | inalterado | tudo |

Nenhum cenário só com o Flowlist atinge 40 GiB livres: mesmo o cenário A
deixa faltando ≈25 GiB, a buscar em outros projetos de `~/projetos`.
O Flowlist é o maior alvo individual identificado (8,73 GiB segundo o
contexto da Muse; 8,7G medidos aqui), mas não basta sozinho.

## 7. Riscos — o que se perde ao apagar `target/`

- **Código-fonte: nada.** Fontes, `Cargo.lock`, `vendor/gpui` e histórico
  Git estão fora de `target/`; working tree está limpa.
- **App atual: nada.** `dist/Flowlist.app` (0.14.3) e os artefatos
  `.dmg`/`.zip` da 0.14.3 em `dist/` permanecem intactos — `cargo clean`
  não toca em `dist/`.
- **Perde-se:** todo o cache de compilação — builds incrementais, binários
  `target/debug/flowlist` e `target/release/flowlist`. O próximo build vira
  frio (§5). Os binários são recompiláveis de forma determinística a partir
  de `HEAD` + `--locked` (mesmo caminho de `scripts/package.sh:44`).
- **Risco residual:** se o próximo rebuild for necessário com o disco ainda
  a 97%, ele pode falhar por falta de espaço no meio da linkagem. Mitigação:
  executar a limpeza do Flowlist junto com a de outros projetos, ou aceitar
  reconstruir só após recuperar folga suficiente.

## 8. Comando exato proposto (executar só com aprovação do Marcos)

Cenário A (recomendado como padrão — caminho canônico do Cargo):

```bash
cd ~/projetos/Flowlist
cargo clean
df -h .
git status --short
```

Esperado: `target/` removido, ≈8,6 GiB liberados, `git status` continua
limpo (a não ser por este arquivo de auditoria, ainda não commitado).

Alternativa B (conservar o release para empacotar sem rebuild frio):

```bash
cd ~/projetos/Flowlist
cargo clean --profile dev
df -h .
git status --short
```

Esperado: libera os 7,1 GiB do perfil dev; `target/release/` (1,5G) fica.

Não usar como primeira opção `rm -rf target` manual: `cargo clean` é o
comando do dono, remove exatamente o que o Cargo colocou lá e falha de
forma audível se algo estiver errado. (Equivalência prática: ambos removem
o mesmo diretório ignorado.)

## 9. Gates

Antes de aprovar a limpeza, conferir:

- [x] `git status` limpo, branch `main` sincronizada com `origin/main`.
- [x] `git check-ignore -v target` → `.gitignore:1:/target`.
- [x] `git ls-files target | wc -l` → `0`.
- [x] App atual preservado fora de `target/`: `dist/Flowlist.app` presente.
- [ ] Aprovação explícita do Marcos para o comando do §8.
- [ ] Decisão sobre os backups antigos em `dist/` (0.14.1/0.14.2, ~41M) —
      opcional, impacto irrelevante na meta.

Depois da limpeza (quando o Marcos aprovar e executar), verificar:

```bash
df -h .                                  # livre deve ter subido ~8,6 GiB
du -sh target 2>/dev/null || echo "target removido"
git status --short                       # sem deleções rastreadas
cargo check --offline --locked           # cronometrar o rebuild frio 1x
scripts/gui-smoke.sh                     # requer display (ver docs/gui-automation.md)
```

## 10. Integridade desta auditoria

- Comandos executados: somente leitura — `git status/log/ls-files/
  check-ignore`, `du`, `df`, `find`+`stat` amostrados, `ls`, `cat` de
  `.gitignore`/`Cargo.toml`/trechos de `scripts/package.sh`,
  `cargo --version`/`rustc --version`.
- **Não** executados: `cargo clean`, `cargo check`, `cargo build`, nenhum
  `rm`/move/stage/commit/push.
- Único arquivo novo: este `ESTADO-FLOWLIST-DISCO-2026-12-13.md`.
  Conferência pós-escrita: `git status --short` deve mostrar apenas este
  arquivo como untracked (nenhum arquivo rastreado modificado).
- Efeito colateral conhecido e reversível: uma varredura `find`+`stat`
  sobre `target/` foi interrompida (SIGTERM) por lentidão após ~120s;
  produziu apenas a leitura do timestamp mais recente (§5) e não alterou
  nenhum arquivo.

## Apêndice — comandos de reprodução

```bash
git status --short --branch
git log -1 --format="%H %ci %s"
git check-ignore -v target target/debug
git ls-files target | wc -l
du -d 1 -h . | sort -hr
du -sk target/debug/build target/debug/incremental target target/release
ls -lh target/debug/flowlist target/release/flowlist
stat -f '%Sm %z %N' -t '%Y-%m-%d %H:%M:%S' target/release/flowlist
df -h .
```
