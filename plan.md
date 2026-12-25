# Plan: gefaseerde splitsing van provider, agentloop en sessies

## 1. Status en scope

Dit document is een architectuurrichting en een gefaseerd uitvoeringsplan. Het is nog geen voltooide migratie.

### Feitelijke uitgangspositie

**Peildatum:** 2026-12-25 (Europe/Amsterdam). De branch- en working-tree-status hieronder is een momentopname.

Bij de laatste controle was dit de stand:

- Branch: `refactor`, na rebase op `main` (`a2479b7`) lokaal `ahead 13, behind 9` van `origin/refactor`; niet gepusht. `main` en `develop` zijn ongewijzigd.
- Laatste gecontroleerde code-commit: `24523f9` (`plan: fase 4 geïmplementeerd`); de refactor-commits zijn zonder conflicts op `main` gerebased. Daarmee zijn alle functionaliteiten uit `main`, inclusief spraakdictatie (`crates/baudet-ui/src/speech/*`) en `speech_locale`, behouden. De oude PR #22-commits zijn nu `3e9ccd5`, `f17bbb4`, `087badb`, `23757c0`, `dd2a0a2`; fase 3/4 en documentatie zijn `7eb85c4`, `50f5894`, `2eb9c53`, `24523f9`.
- Fase 0 is gestart, maar niet volledig afgerond. Fase 1 is als verticale proef geïmplementeerd. Fase 2, fase 3 en fase 4 zijn geïmplementeerd; fase 5 is als compositiecontrole afgerond zonder productiecodewijzigingen.
- De gebruiker heeft fase 3 afgerond verklaard op basis van een groene `cargo test --workspace --locked --no-fail-fast` buiten de Codex-sandbox. `cargo fmt --all -- --check` en `cargo clippy --workspace --all-targets --locked -- -D warnings` zijn op de gerebasede `refactor` (`24523f9`) groen.
- Fase 4 is geïmplementeerd met `baudet-session` als sessiefacade en `AppState` als ongewijzigde publieke facade; de gerichte tests zijn groen. Na de rebase op `main` heeft de volledige workspace-test in deze harness dezelfde bekende Rosetta-/rechtenfouten in 4 targets, plus één timing-afwijking in `baudet-backend --test stream_closure` die geïsoleerd 9/9 groen is; de spraaktests (6/6) zijn groen. De groene workspace-run van de gebruiker blijft hiervoor de referentie.
- Na de rebase zijn `cargo clean` + `cargo build --workspace --locked`, `cargo clippy --workspace --all-targets --locked -- -D warnings` en de spraaktests (6/6) groen; de workspace-test in deze harness heeft alleen de bekende 10 Rosetta-/rechtenfouten in 4 targets.
- De settings→provider-wrapperdependency blijft bewust tijdelijk tot fase 6 en de volledige smoke-afsluiting blijft open; de wrapperdependency wordt pas in fase 6 verwijderd, na een aparte UI-migratie.
- Bestaande front-end/egui-code blijft ongemoeid. Voor deze migratie zijn geen nieuwe front-end-wijzigingen toegestaan.

Aan het begin van fase 0 worden branch, HEAD en working tree opnieuw gecontroleerd met:

```sh
git status --short --branch
git log -1 --oneline
```

Bij een afwijking wordt deze statussectie bijgewerkt voordat productiecode wordt verplaatst.

### Verificatestatus — geen tegenstrijdige green-claims

- Eerdere handmatige workspace-runs door de gebruiker op `e77f461` waren groen. Dat is een historische baseline, geen bewijs dat de huidige workspace in deze omgeving zonder fouten is.
- De actuele gerichte fase-1-controles zijn groen: de provideradaptertests (2), scripted-backendtests (5), app-turnflowtests (12) en protocolcontracttests (11), plus `cargo fmt --all -- --check`, `cargo check --workspace --locked`, workspace-clippy en een clean workspace-build.
- Op 2026-12-19 21:04 CET meldt de gebruiker: **alle tests ok** bij de handmatige testrun. Dit is een door de gebruiker gerapporteerd resultaat; ik heb de commando's niet zelf opnieuw uitgevoerd. De eerdere sandbox-/approvalblokkade is voor die handmatige run daarmee opgelost.
- Eerdere sandbox- en elevated runs in deze Codex-omgeving hadden bekende Rosetta/shell- en sandboxfouten in onder andere `stop_turn`, `trust_elevated`, `baudet-tool` en ACP. Die historische observaties zijn niet als bewijs van een productregressie of van de latere handmatige run gebruikt.
- De elevated runs van de backend-`slow_server`- en `stream_closure`-tests zijn groen: **4/4** en **9/9** tests. Dit vervangt de eerdere sandboxblokkade voor deze twee fixtures; het is geen volledige workspace- of smoke-greenclaim.
- Eerder handmatig bevestigde smoke-onderdelen: chat/LLM/MCP, compaction en hervatten, stop, scrolling, approvals accepteren/weigeren, steer, een ACP MCP-call, en openen/opslaan zonder opslagconversie.
- Streaming deltas zijn handmatig bevestigd. De gebruiker meldt vervolgens dat het betreffende smoke-item ook goed is; de precieze scope (reasoning/usage of ACP cancel met events) is in de chat niet eenduidig. Daarom is er nog geen onvoorwaardelijke claim dat de volledige smoke-test groen is.
- **Actuele Docker-/testrun (deze sessie):** de tijdelijke container `baudet-trixi-smoke` is gestopt en verwijderd. De tests en de ACP-smoke zijn uitgevoerd in de bestaande trixi-omgeving `baudet-ci-linux` (`baudet-ci-linux:latest`, ARM64), via `docker run --rm`.
- **Lokale macOS-run door de gebruiker:** het commando `cargo test --workspace --locked --no-fail-fast -- --test-threads=1 --include-ignored` is volgens de gebruiker zonder fouten voltooid. Op macOS zijn de vijf `workspace_tests` niet ignored; de `ignore`-attributen gelden alleen voor Linux. Deze lokale groene run is dus niet hetzelfde als de Linux/Docker-run.
- De volledige workspace-test in die image eindigde met **exit 101**. Vier targets faalden: `baudet-app --test persistence`, `baudet-app --test stop_turn`, `baudet-app --test trust_elevated` en `baudet-tool --lib`.
- Een gerichte herhaling via het elevated Docker-commando gaf: `persistence` **24 passed / 1 failed** (`plain_git_calls_reach_approval_before_staging_and_committing`); `stop_turn` **2 passed / 2 failed**; `trust_elevated` **2 passed / 1 failed**; `baudet-tool --lib` **278 passed / 10 failed / 5 ignored**. Bij `baudet-tool` ontbreekt onder meer `/usr/bin/bwrap` (Bubblewrap), waardoor een deel van de fouten een omgevingsoorzaak heeft. De overige fouten zijn nog niet als productregressie of als testfout vastgesteld.
- De ACP-smoke in de trixi-omgeving `baudet-ci-linux` was **groen**: endpoint `http://192.168.1.2:8000/v1`, model exact `NemoChonk-Nano-95B-A7B-Preview-oQ4e-mtp`, assistent-tekst `TRIXIE_SMOKE_OK` en `stopReason=end_turn`. Er is geen ander model geladen of gestart.
- De workspace-testrun is **geen groene workspace-mijlpaal**. De met `--rm` gestarte testcontainers zijn automatisch verwijderd; bestaande productcode, tests en working-tree-wijzigingen zijn niet gewijzigd.

## 2. Doel en harde randvoorwaarden

Het doel is provider, agentloop en sessie duidelijk te scheiden zonder bestaand gedrag te wijzigen:

1. **Provider**: modeldiscovery, request/response-mapping, HTTP/SSE-transport en credentials.
2. **Agentloop**: model/tool-turns, herstel, sturing, annuleren en iteratielimieten.
3. **Sessie**: geschiedenis, context, compaction, paging en persistentie.

Harde randvoorwaarde voor iedere fase:

- Bestaande openbare contracten blijven werken: `ThreadEvent`/ACP JSON-RPC, Responses- en Chat-Completions-wireformaten, JSONL/rollout-opslag en de bestaande `AppState`-facade waar nodig.
- Oude modules mogen tijdelijk `pub use`-compatibiliteitslagen behouden. Verwijdering gebeurt pas in een latere, expliciete fase.
- Geen databasmigratie, geen nieuwe productfeature en geen wijziging van standaardinstellingen.
- Tooluitvoering blijft via het bestaande `ToolContext`-pad: maprechten, approvals, MCP-regels en OS-sandboxing blijven intact.
- Provider, agentloop en sessie krijgen geen nieuwe afhankelijkheid op `egui`, ACP of `AppState`.
- Credentials komen niet in sessies, agent-events of logs terecht.
- Er wordt geen luisterende A2A-/netwerkpoort geïntroduceerd.
- **Front-end/egui, statusregel en message footer zijn buiten scope.** Een daadwerkelijke UI-migratie vereist expliciete nieuwe toestemming en een apart plan.
- **Modellen:** voor de normale code- en testcontroles worden geen modellen geladen. Voor een smoke test op **trixi/docker** is uitdrukkelijk alleen `NemoChonk-Nano-95B-A7B-Preview-oQ4e-mtp` toegestaan; er mag geen ander model worden geladen of gestart. Fase 1 zelf gebruikte scripted fixtures; Codex heeft geen live model-smoke uitgevoerd.

## 3. Huidige dependency map en eigenaarschap

Dit is de map op basis van de huidige manifests en modules. De gewenste volgorde is een hypothese tot fase 1 de verticale proefmigratie heeft gevalideerd.

| Crate | Huidige eigenaar | Interne afhankelijkheden |
|---|---|---|
| `baudet-core` | Delen van protocol, items, messages, events en completionmarkers | geen interne crate |
| `baudet-provider` | Model listing, endpointnormalisatie, credentials, protocol-dialecten en discovery | geen interne crate |
| `baudet-store` | `Session`, `Transcript`, repository/rollout, contextlimits, paging | `baudet-core` |
| `baudet-backend` | `Backend`, `SendRequest`, `TurnHandle`, HTTP/SSE, Responses/Chat-mapping, scripted backend en compatibele discovery-re-exports | `baudet-core`, `baudet-provider` |
| `baudet-settings` | Settings/configuratie en een tijdelijke provider-compatibiliteitswrapper | `baudet-core`, `baudet-provider`, `baudet-store`, `baudet-i18n` |
| `baudet-projects` | Projectcatalogus, permissions en tool-gate | `baudet-core`, `baudet-store` |
| `baudet-tool-port` | Neutrale tool-, resultaat- en runnercontracten | `baudet-core` |
| `baudet-agent` | `tool_loop`, `turn_source`, call-extractor en agent-toolcontracten; geen concrete tools | `baudet-core`, `baudet-tool-port` |
| `baudet-tool` | Tools, approvals/sandboxing, MCP, git, tool-transcriptlogica en tijdelijke re-exports naar `baudet-agent` | `baudet-core`, `baudet-store`, `baudet-agent`, `baudet-tool-port` |
| `baudet-session` | `SessionManager`: laden, opslaan, wisselen, paging en compaction-commit van de actieve sessie | `baudet-core`, `baudet-store` |
| `baudet-app` | `AppState`-facade, turn-adapter in `session/tool_turn.rs`, compactionbeleid, providerconfiguratie en ACP-adapter | `baudet-core`, `baudet-agent`, `baudet-session`, `baudet-provider`, `baudet-backend`, `baudet-store`, `baudet-tool`, `baudet-settings`, `baudet-projects` |
| `baudet-ui` | egui en directe imports van onder andere backend/scripted backend | `baudet-app` en meerdere lagere crates |

Kernpunten voor de fasering:

- `baudet-app` is de centrale koppellaag en mapt settings naar `baudet-provider`-configuratie; orchestratie, compaction en ACP blijven daar tijdelijk.
- `baudet-tool` bezit zowel de agentloop als de tools. Die moeten later worden gescheiden; tools en approvals verhuizen niet mee met de loop.
- `baudet-store` bezit sessiestate en context/persistentie. De sessielaag kan daarom worden geëxtraheerd zonder het opslagformaat te wijzigen.
- Protocol- en modeldiscovery staan in de nieuwe `baudet-provider`-crate. `baudet-backend` en `baudet-settings` behouden compatibele paden voor bestaande consumers; de UI is niet gewijzigd.
- `baudet-ui` heeft directe backend-imports. Die zijn geen reden om nu de front-end aan te passen; ze worden alleen gedocumenteerd als latere migratierisico.

### Doelarchitectuur — richting

- `baudet-app` blijft de compositiewortel en composeert provider, agentloop, sessie, tools, settings en projects.
- Provider beheert alleen transport en wire-mapping; agentloop alleen turns via provider- en tool-ports; sessie alleen geschiedenis, context en persistentie.
- `baudet-tool` blijft de securitygrens voor tools, approvals, maprechten en sandboxing.
- UI en ACP gebruiken bestaande facades. Er worden in deze uitvoering geen egui-bestanden gewijzigd.

## 4. Proportioneel verificatiemodel

### Na iedere kleine fase

De volgende controles zijn voldoende om te aantonen dat het product compileert en het moeilijker gedrag behouden blijft:

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
```

Daarnaast draaien alleen de tests die bij de verplaatste modules en contracten horen. De concrete tests staan bij iedere fase. Clippy wordt gericht op de gewijzigde crates gedraaid; een workspace-clean build is niet vereist na iedere stap.

### Op logische mijlpalen

Volledige verificatie is verplicht aan het einde van fase 0 (baseline), fase 1 (verticale proef), fase 3 (agent), fase 5 (app) en fase 6 (eindcontrole):

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clean
cargo build --workspace --locked
```

De volledige smoke-lijst is de baseline voor fase 0 en wordt op die mijlpalen opnieuw gedaan. Tussen mijlpalen volstaat een korte smoke van het pad dat die fase raakt.

- Bij een falende test: draai eerst exact dezelfde test elevated en leg de output vast. Pas als dat ook faalt, onderzoek je code of test. Bestaande tests niet aanpassen om sandbox-, proces- of architectuurfouten te verbergen.
- Een fase is alleen afgerond als de gerichte controles slagen, de bestaande facades compileren en het product via de bestaande entrypoints bruikbaar blijft.
- Bij een mislukte fase: niet verder migreren; corrigeer of rollback naar de vorige werkende fase.

### Toestemming voor elevated tests

De gebruiker heeft toestemming gegeven om testcommando's met de vereiste toestemmingsmodus buiten de Codex-sandbox te draaien. Deze toestemming geldt alleen voor tests die TCP, Git, lokale processen of de bestaande macOS-toolroute gebruiken. Ze wijzigt geen productcode, tests of tool-approvals en geeft geen vrijgave voor andere commando's of het omzeilen van Baudets eigen rechten en approvals.

## 5. Fase 0 — Baseline, dependency map en minimale contracten

**Doel:** alleen het gedrag vastleggen dat bij de splitsing echt risico loopt. Geen brede testcampagne en geen productieverplaatsing.

### Minimale publieke contracten

| Contract | Waarom het risico loopt | Bestaand bewijs / fase-0-actie |
|---|---|---|
| `ThreadEvent` en ACP JSON-RPC | thread/turn-scoping, methodnamen en optionele usage moeten ongewijzigd blijven | Bestaande `protocol_contract.rs` en ACP-tests; behoud de nieuwe JSON-roundtrip-test en voeg alleen een test toe bij een aantoonbaar gat |
| Provider wire/stream | Responses en Chat Completions, deltas, reasoning, usage, finish/error, stop en `previous_response_id` | Bestaande backend-tests; kies één Responses- en één Chat-fixture als characterisatietest, niet alle scenario's opnieuw schrijven |
| Sessie/opslag | Bestaande JSONL/rollout-records, hervatten, paging en compaction moeten zonder conversie werken | Bestaande store/persistence-tests; één read/write-roundtrip en één hervat-/compactionfixture volstaan als er een gat is |

Toolapprovals en sandboxing zijn een boundary-contract voor fase 3, niet aanleiding voor een nieuwe brede fase-0-testcampagne. Bestaande tooltests worden op dat moment gebruikt.

### Opleveringen

- Deze factuele status en dependency map.
- De drie minimale contracten hierboven, met bestaande fixtures en alleen ontbrekende tests.
- Baseline-resultaten van de mijlpaalcontroles; omgevingsfouten apart gedocumenteerd.
- De smoke-baseline, inclusief de nog open streaming- en ACP-cancelcontroles.

### Acceptatiecriteria

- Fase 0 wijzigt geen productiecode of opslagformaat; alleen tests en documentatie.
- Nieuwe tests gebruiken Given–When–Then en testen via publieke interfaces.
- De dependency map is beoordeeld en de volgorde provider → agent → sessie is een expliciete hypothese voor fase 1.
- De baseline-controles zijn uitgevoerd. Als de omgeving dat niet toelaat, blijft fase 0 open met een concrete omgevingsrapportage; er wordt geen kunstmatige green-status geschreven.

### Rollback

Alleen nieuw toegevoegde tests en documentatie verwijderen. Bestaande productcode en tests blijven ongemoeid.

## 6. Fase 1 — Verticale provider-proefmigratie (mijlpaal)

**Doel:** onderzoeken of de provider eerst kan worden gescheiden zonder tools, sessies of UI mee te nemen.

### Huidige implementatiestatus

- `crates/baudet-backend/src/provider.rs`: tijdelijke `Provider`-trait en `BackendProviderAdapter`; de adapter behoudt tijdelijk de bestaande `SendRequest`, `TurnHandle` en `Backend`-facade.
- `crates/baudet-backend/src/lib.rs`: publiceert de providermodule.
- `crates/baudet-app/src/provider.rs`: gebruikt de adapter alleen voor `Protocol::Responses`; Chat Completions blijft het bestaande pad.
- `crates/baudet-backend/tests/provider_adapter.rs` en `crates/baudet-app/tests/turn_flow.rs`: scripted contract- en app-turntests.
- `crates/baudet-core/tests/protocol_contract.rs`: fase-0 JSON-roundtripcontracttest.
- Er zijn geen egui-bestanden, sessies, settings of opslagformaten gewijzigd en geen modellen geladen of servers gestart.

### Verificatie van deze proef

| Controle | Resultaat |
|---|---|
| `cargo test -p baudet-backend --test provider_adapter --test scripted_backend --locked --no-fail-fast -- --test-threads=1` | Groen: 2 + 5 tests |
| `cargo test -p baudet-app --test turn_flow --locked --no-fail-fast -- --test-threads=1` | Groen: 12 tests |
| `cargo test -p baudet-core --test protocol_contract --locked --no-fail-fast -- --test-threads=1` | Groen: 11 tests |
| `cargo fmt --all -- --check`, `cargo check --workspace --locked` en workspace-clippy | Groen |
| `cargo clean && cargo build --workspace --locked` | Groen |
| Handmatige testrun(s) door de gebruiker na de eerder genoemde commando's | Alle tests ok gemeld op 2026-12-19 21:04 CET; niet door Codex herhaald |

**Mijlpaalstatus:** de proef is geïmplementeerd en de gerichte controles zijn groen. De testblokkade is volgens de gebruiker handmatig opgelost en streaming deltas zijn bevestigd. De laatste handmatige melding is genoteerd zonder een scope aan te nemen; de volledige smoke-afsluiting blijft daarom open. Fase 2 is daarna op expliciete opdracht geïmplementeerd, maar nog niet formeel afgerond.

### Scope en modules

- Maak één smalle `Provider`-adapter voor één Responses-streamingpad.
- Behoud de bestaande `Backend`-facade als productiepad voor alle andere paden.
- Verplaats geen discovery, tools, sessiestate of UI in deze proef.

### Tijdelijke grens in deze proef

Voor dit ene pad wordt de bestaande backend achter `BackendProviderAdapter` geëxposeerd. De concrete `ResponsesBackend`-constructie blijft tijdelijk in `baudet-app`; de providerabstractie is nog geen volledige vervanging van de backendfacade. Er ontstaat geen nieuwe crate-cyclus.

### Acceptatie en tests

- De bestaande `Backend`- en `ThreadEvent`-interfaces blijven compatibel.
- Deltas, reasoning, usage, response IDs, finish reasons, errors, stop en `previous_response_id` blijven identiek voor de vastgelegde fixture.
- De backend- en scripted-tests plus één gerichte app-turn-test slagen.
- De volledige mijlpaalcontroles uit sectie 4 zijn groen.
- **Mijlpaal:** fase 1 is bewust een mijlpaal. Naast de gerichte tests zijn de volledige controles uit sectie 4 verplicht; alleen de gerichte tests afronden is niet voldoende voor fase 1.
- **Gate:** als de proef aantoont dat provider tool- of sessiekennis nodig heeft, stop dan en herzie de volgorde voordat fase 2 start.

### Rollback

Verwijder de adapter of zet hem achter de bestaande `Backend`-facade. De oude backend blijft het productiepad.

## 7. Fase 2 — Discovery en settings scheiden

**Doel:** discovery verhuizen zonder een cyclus tussen settings, provider en app te introduceren.

### Geïmplementeerde fase-2-extractie

- Nieuw: `crates/baudet-provider` met `listing.rs` (endpointnormalisatie, model listing, credentialmaskering) en `discovery.rs` (protocol en scanning).
- `crates/baudet-backend/src/protocol.rs`, `provider.rs` en `openai.rs` behouden compatibele re-exports. De `non_exhaustive`-matches in `transport.rs` krijgen expliciete foutafhandeling voor toekomstige varianten.
- `crates/baudet-settings/src/provider.rs` is een dunne compatibiliteitswrapper voor de bestaande UI-facade.
- De directe `reqwest`-dependency van `baudet-settings` is verwijderd; HTTP listing zit alleen in `baudet-provider`.
- `crates/baudet-app/src/acp.rs` en `provider.rs` gebruiken `baudet_provider` rechtstreeks en mappen settings naar providerconfiguratie.
- Er zijn geen UI-bestanden, settingsformaten, credentials of model-servers gewijzigd.

### Verificatie van deze stap

| Controle | Resultaat |
|---|---|
| `BAUDET_LIVE_MODELS_URL=http://127.0.0.1:9/v1 cargo test -p baudet-provider --lib --locked --no-fail-fast -- --test-threads=1` | Groen: 18 tests; live probe bewust naar een gesloten poort |
| `cargo test -p baudet-settings --lib --locked --no-fail-fast -- --test-threads=1` | Groen: 35 tests |
| `cargo test -p baudet-backend --test discovery --test openai_shapes --test provider_adapter --locked --no-fail-fast -- --test-threads=1` | Groen: 7 + 41 + 2 tests |
| `cargo test -p baudet-app --test history --test turn_flow --locked --no-fail-fast -- --test-threads=1` | Groen: 6 + 12 tests |
| `cargo test -p baudet-ui --test startup_args --locked --no-fail-fast -- --test-threads=1` | Groen: 12 tests |
| `cargo check --workspace --locked` en workspace-clippy | Groen |
| Elevated run van de backend unit-tests, `slow_server` en `stream_closure` | Groen: **4/4 `slow_server`** en **9/9 `stream_closure`** tests |

**Status:** de verticale extractie is geïmplementeerd en alle genoemde gerichte controles zijn groen, inclusief de elevated TCP-tests (**4/4** en **9/9**). De gebruiker heeft een lokale macOS-workspace-run zonder fouten gerapporteerd. De aparte Linux/Docker-workspace-run heeft nog failures; die worden niet als lokale macOS-fouten présentéerd. Fase 2 is nog niet formeel afgerond: de settings→provider-wrapperdependency blijft bewust tijdelijk tot fase 6 en de volledige smoke-afsluiting is nog open. De wrapperdependency wordt pas in fase 6 verwijderd, na een aparte UI-migratie. De ACP-smoke in de trixi-omgeving `baudet-ci-linux` is groen met exact `NemoChonk-Nano-95B-A7B-Preview-oQ4e-mtp`; er is geen ander model geladen of gestart.

### Scope en modules

- Inventariseer en verplaats alleen de discoverypaden uit `baudet-settings/src/provider.rs` en `baudet-backend/src/protocol.rs`.
- Settings blijven configuratie; `baudet-app` mapt settings naar providerconfiguratie.
- Geen settingsformaat of credentialgedrag wijzigen.

### Afhankelijkheid die verdwijnt

Definitief `baudet-settings` geen afhankelijkheid op de nieuwe providerlaag en krijgt provider geen afhankelijkheid op `baudet-app`. Voor deze fase is een tijdelijke settings→provider compatibiliteitswrapper nodig om de UI ongemoeid te laten; die dependency wordt in fase 6 verwijderd.

### Acceptatie en tests

- Endpointnormalisatie, model listing, protocol scanning en credentialmaskering blijven identiek.
- Bestaande settings- en discovery-tests slagen.
- Gerichte `cargo check --workspace --locked` en de relevante tests zijn groen.

### Rollback

Discovery op de bestaande plek laten staan en alleen de mapping toevoegen; geen settings- of wireformaat wijzigen.

## 8. Fase 3 — Agentloop extracten achter de bestaande facade

**Doel:** de model/tool-lus scheiden van de concrete tools zonder `AppState` of `ThreadEvent` te breken.

### Scope en modules

- Verplaats `baudet-tool/src/tool_loop.rs` en `turn_source.rs` achter een agentmodule/crate, met tijdelijke re-exports.
- Laat toolimplementaties, approvals, MCP, git en sandboxing in `baudet-tool` staan.
- `baudet-app/src/session/tool_turn.rs` wordt alleen een adapter naar de agentloop; sessiestate blijft op zijn plaats.

### Afhankelijkheid die verdwijnt

De agentloop importeert geen concrete HTTP-, storage- of UI-module. `baudet-app` componeert de agent via ports in plaats van de loop zelf te bezitten.

### Acceptatie en tests

- Bestaande `tool_loop`-, `turn_source`-, retry-, sturings- en stop-tests slagen via de publieke interfaces.
- Toolapprovals en sandboxing gebruiken nog steeds het bestaande pad.
- De volledige mijlpaalcontroles uit sectie 4 zijn groen.

### Geïmplementeerde fase-3-extractie

- Nieuwe crates `baudet-agent` en `baudet-tool-port`; `tool_loop.rs` en `turn_source.rs` verhuisd naar `baudet-agent`, toolcontracten naar `baudet-tool-port`.
- `baudet-tool` behoudt tijdelijke `pub use`-re-exports (`call_extractor`, `tool_loop`, `turn_source`, `tool::*`); bestaande consumers en testpaden blijven werken.
- `baudet-app/src/session/tool_turn.rs` gebruikt de agentloop via poorten; `AppState` en `ThreadEvent` zijn niet gewijzigd.
- `baudet-agent` en `baudet-tool-port` importeren geen `AppState`, `baudet-store`, `baudet-backend`, HTTP, egui of ACP.

**Status:** fase 3 is door de gebruiker afgerond verklaard. `cargo fmt --all -- --check` en `cargo clippy --workspace --all-targets --locked -- -D warnings` zijn op `dd2a0a2` (en na rebase op `24523f9`) groen; `cargo test --workspace --locked --no-fail-fast` is door de gebruiker buiten de sandbox groen gerapporteerd. De clean build en de volledige smoke-lijst uit sectie 4 zijn voor deze commit niet opnieuw door Codex uitgevoerd; er wordt geen onvoorwaardelijke smoke-greenclaim gedaan.

### Rollback

De oude `ToolLoop`/`TurnSource`-paden en de `AppState`-facade opnieuw als productiepad gebruiken; de nieuwe agentmodule blijft alleen een optionele adapter.

## 9. Fase 4 — Sessie extracten zonder opslagmigratie

**Doel:** sessielevenscyclus scheiden van `AppState`, met exact hetzelfde opslagformaat.

### Scope en modules

- Extraheer laden, opslaan, wisselen en paging uit `AppState` naar een `SessionManager`.
- `baudet-store` blijft voorlopig de storage-implementatie; er is geen nieuwe database of conversie.
- Context/compactionbeleid verhuist alleen achter een port als dat voor deze fase nodig is.

### Afhankelijkheid die verdwijnt

`AppState` bezit geen sessielevenscyclus meer; het gebruikt de sessiefacade. Provider en agent krijgen geen sessiestate impliciet mee.

### Acceptatie en tests

- Bestaande JSONL/rollout-fixtures worden zonder conversie gelezen en geschreven.
- Summary, `previous_response_id`, persisted boundaries, paging en compaction blijven correct.
- Bestaande persistence-, store-, compaction- en projecttests slagen.

### Geïmplementeerde fase-4-extractie

- Nieuwe crate `baudet-session` met `SessionManager`, die `transcript`, `active` en `project` bezit en laden, opslaan, wisselen, paging, compaction-commit en storage-attach implementeert.
- `AppState` behoudt exact dezelfde publieke facade en display-state (`rows`); sessiemethoden delegeren naar `SessionManager`. De turn-adapter in `session/tool_turn.rs` gebruikt `sessions.active()`.
- De pure completionmarker-helper verhuisde naar `baudet-core::completion` en blijft via `baudet_agent::tool_loop` gereëxporteerd, zodat `baudet-session` geen afhankelijkheid op `baudet-agent` heeft.
- `baudet-store` blijft de enige storage-implementatie; er is geen nieuw opslagformaat, database of conversie.
- Vijf BDD-tests op `SessionManager` dekken herstel van messages/`previous_response_id`, wisselen van project en storage, paging zonder duplicaten, compaction-commit en marker-sanitizing.

**Status:** fase 4 is geïmplementeerd. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, de unit-tests van `baudet-session`, `baudet-core`, `baudet-store` en `baudet-app`, en de bestaande `persistence`-, `history`-, `reducer`- en `turn_flow`-tests zijn groen. De volledige workspace-test in deze harness vertoont uitsluitend dezelfde 10 bekende Rosetta-/rechtenfouten in 4 targets als vóór deze fase; er zijn geen nieuwe failures. De clean build, volledige smoke-lijst en een eigen groene workspace-run van de gebruiker voor `24523f9` staan nog open, dus er wordt geen onvoorwaardelijke mijlpaal-greenclaim gedaan.

### Rollback

De bestaande `AppState`/`Transcript`-paden opnieuw als productiepad gebruiken. Geen migratiescript of formattering van bestaande bestanden.

## 10. Fase 5 — App als compositiewortel

**Doel:** `baudet-app` componeert provider, agent, sessie, tools, settings en projects, zonder eigen turn- of storage-logica te dupliceren.

### Scope en modules

- Verplaats alleen de compositielaag in `baudet-app`.
- Bestaande UI- en ACP-facades blijven werken. Er worden geen egui-bestanden aangepast.
- Een daadwerkelijke UI-migratie is niet toegestaan en vereist een apart, expliciet toestemmingstraject.

### Afhankelijkheid die verdwijnt

Provider, agent en sessie importeren geen `AppState`, UI of ACP. `baudet-app` is de enige compositielaag.

### Acceptatie en tests

- Desktop en ACP gebruiken dezelfde bestaande applicatiefacade en events.
- Bestaande app-, ACP- en persistentietests slagen.
- De volledige mijlpaalcontroles uit sectie 4 zijn groen.

### Vastgestelde compositie

- `baudet-app/src/provider.rs` is de enige settings→endpoint→backend-compositie; zowel `baudet-ui/src/app.rs` als `baudet-app/src/acp.rs` gebruiken `endpoint_from_settings`, `configured_backend` en `AppState::new`.
- `AppState` composeert `SessionManager`, `baudet-agent` en de bestaande toolports; `baudet-app/src/acp.rs` en `baudet-app/src/session/tool_turn.rs` blijven de enige turn-adapters.
- `baudet-provider`, `baudet-agent` en `baudet-session` importeren geen `AppState`, UI of ACP.
- Er zijn in deze fase geen egui-bestanden of productiecode gewijzigd; de resterende directe imports van lagere crates in `baudet-ui` zijn expliciet buiten scope en horen bij een latere, apart goedgekeurde UI-migratie.

**Status:** fase 5 is als compositiecontrole afgerond zonder extra productiecode. `cargo fmt --all -- --check`, `cargo clean` + `cargo build --workspace --locked`, `cargo clippy --workspace --all-targets --locked -- -D warnings` en de spraaktests (6/6) zijn groen. `cargo test --workspace --locked --no-fail-fast` in deze harness heeft uitsluitend dezelfde 10 bekende Rosetta-/rechtenfouten in 4 targets als vóór fase 5; er zijn geen nieuwe failures en `baudet-backend --test stream_closure` is nu volledig groen. De volledige smoke-lijst uit sectie 4 en een eigen groene workspace-run van de gebruiker op de gerebasede `refactor` staan nog open, dus er wordt geen onvoorwaardelijke smoke-greenclaim gedaan.

### Rollback

De vorige app-compositie en facades herstellen; geen bestaande sessies, settings of UI wijzigen.

## 11. Fase 6 — Compatibiliteitslagen opruimen

**Doel:** pas verwijderen wat daadwerkelijk geen consumers meer heeft. Async-opruiming is optioneel en geen onderdeel van deze fase tenzij apart goedgekeurd.

### Scope en modules

- Verwijder alleen oude re-exports en dode code na controle van alle consumers.
- Geen front-end-/egui-opruiming zonder nieuwe toestemming.

### Acceptatie en tests

- Alle volledige controles en smoke tests uit sectie 4 zijn opnieuw groen.
- Er is geen wire-, ACP- of opslagcontract onbedoeld gewijzigd.
- Als async-opruiming niet nodig is, wordt die overgeslagen; het product blijft gewoon werkend.

### Rollback

De vorige compatibiliteitslagen en het vorige eventpad herstellen. Een eventuele async-wijziging apart terugdraaien.

## 12. Security- en afhankelijkheidsregels

- `provider` mag geen `app`, `session`, `tool` of `ui` importeren.
- `agent` mag geen HTTP of storage implementeren en geen directe dependency op `AppState`, `egui` of ACP hebben.
- `session` mag geen modeltransport of tooluitvoering implementeren.
- `tool` blijft verantwoordelijk voor approvals, maprechten en sandboxing.
- `app` is de enige compositielaag waar settings, projects en runtime-afhankelijkheden samenkomen.
- Bestaande security- en redactieregels blijven acceptatiecriteria en veranderen niet tijdens de refactor.

## 13. Einde van het plan

Het doel is bereikt wanneer:

- de verticale proef heeft aangetoond dat de gekozen volgorde klopt;
- provider, agentloop en sessie acyclische afhankelijkheden hebben;
- UI en ACP via dezelfde bestaande applicatiefacade werken zonder nieuwe front-end-wijzigingen;
- alle wire-, ACP- en opslagcontracten compatibel zijn;
- de mijlpaalcontroles en smoke tests zijn uitgevoerd en geslaagd;
- er geen migratie van bestaande sessies of settings nodig is.

Iedere fase wordt alleen als afgerond beschouwd als het product op dat moment bouwt, de gerichte tests slagen en de bestaande entrypoints bruikbaar blijven. Volledige suites en clean builds volgen op de mijlpalen uit sectie 4.
