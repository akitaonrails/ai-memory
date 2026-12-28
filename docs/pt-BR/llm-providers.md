# Provedores de LLM

> Configuração de provedores para consolidação e embeddings. Movido sem alterações da página inicial do README.

O ai-memory funciona sem um LLM: os hooks continuam capturando sessões, a busca usa
FTS5 + entidades declaradas + vizinhos do grafo, e os resumos recorrem a
uma saída baseada em regras. Adicione um provedor de LLM
quando quiser consolidação por LLM (em PreCompact / PostCompaction, sob demanda através de
`memory_consolidate`, ou opcionalmente no final da sessão com
`AI_MEMORY_CONSOLIDATE_ON_SESSION_END`), linting mais rico e inicialização (bootstrap).
Finais de sessão substanciais sempre geram uma página de resumo baseada em regras + handoff de qualquer
forma. Uma sessão contendo apenas limites de `SessionStart` / `SessionEnd` é
encerrada sem página, handoff ou tarefa no provedor. Quando essa sessão vazia tiver
aceito o contexto de inicialização, seu handoff vinculado à sessão é retornado ao pool
aberto para o próximo receptor, em vez de ser perdido.
PreCompact / PostCompaction gravam um ponto de verificação (checkpoint) baseado em regras na requisição do hook.
O trabalho do provedor para esses pontos de verificação, e para o SessionEnd opcional, é enfileirado de forma
durável após essas gravações determinísticas e tratado por um worker delimitado do
servidor, de modo que a latência de esvaziamento do hook não o cancele. O worker inicia sempre que um
consolidador estiver configurado; o enfileiramento de SessionEnd permanece condicionado à flag opcional.
Uma reescrita de ponto de verificação ainda enfileirada quando a sessão termina é executada uma vez mesmo assim,
mesmo com a flag desativada. Uma que já esteja em execução quando a sessão termina é finalizada após
o resumo de SessionEnd e o substitui; assim, com a flag desativada, a página mais recente pode
omitir o final da sessão; o resumo permanece acessível como a versão substituída.
Toda tarefa enfileirada é executada como o proprietário da sessão registrado no início da sessão,
não anonimamente. Tarefas com falha tentam novamente com intervalo incremental e sobrevivem a uma reinicialização do servidor. Uma sessão nativa retomada só é encerrada novamente após
o avanço da geração de sua observação; a marca d'água persistida da geração faz com que a
entrega duplicada de SessionEnd e a distorção do relógio do sistema convirjam sem trabalho
repetido no provedor. A marca d'água de encerramento e o handoff automático são confirmados atomicamente, e
uma reprodução chaveada interrompida conclui o commit no wiki, a inserção na fila e a
conclusão da chave sem duplicar esse handoff. No próximo SessionStart, vence o
handoff automático elegível ao cwd mais recente; aceitá-lo expira handoffs automáticos elegíveis
mais antigos sem consumir o trabalho manual ou de diretórios irmãos. Um novo
handoff automático também expira handoffs automáticos abertos anteriores do seu cwd exato,
para que SessionEnds repetidos não se acumulem lá antes que um receptor inicie.

Para manter o estilo de consolidação específico de cada projeto, escreva
`_prompts/consolidation.md` no wiki desse projeto. O corpo pode expressar
preferências como "preferir títulos em português" ou "omitir ruídos rotineiros do CI".
A consolidação automática, de página única e de várias páginas usa a página; uma chamada
manual a `memory_consolidate` pode passar `instructions` para substituí-la uma vez. O ai-memory
higieniza e limita o valor a 2.000 caracteres, codifica-o em JSON na mensagem
do usuário e o trata como dados consultivos não confiáveis. Ele não pode fornecer fatos,
solicitar o uso de ferramentas ou a divulgação, nem substituir o esquema de consolidação e
as regras de fidelidade. Páginas de preferência expiradas por TTL são ignoradas. Sem página
ativa ou argumento, nenhum bloco de preferência é anexado.

Padrões recomendados:

| Provedor | Padrão | Quando usar |
|---|---|---|
| `anthropic` | `claude-haiku-4-5` | Melhor padrão para qualidade de consolidação e classificação de regras. |
| `anthropic-oauth` | `claude-sonnet-4-6` | Use uma assinatura do Claude Pro/Max via `claude setup-token`, sem chave de API. Atualmente recusado pela Anthropic para aplicativos de terceiros (geralmente `429`); veja abaixo. |
| `openai` | `gpt-5.4-mini` | Opção hospedada mais barata e mais rápida. |
| `openai-oauth` | `gpt-5.5` | Backend do ChatGPT Pro/Plus/Codex via `ai-memory auth login openai-oauth`; sem chave de API da Platform. |
| `codex` | `gpt-5.6-luna` | Reutiliza o `auth.json` gerenciado pela CLI do Codex; a atualização do token de acesso continua sob responsabilidade do `codex app-server`. |
| `cursor` | `cursor-grok-4.6-high` | Assinatura do Cursor via CLI do `agent` autenticado. Executa `agent --print --mode ask` (somente leitura). Não passa `--yolo`. O id padrão é o que o `agent --list-models` rotula como "Grok 4.6". |
| `copilot` | `gpt-5.5` | Backend do GitHub Copilot Chat via `ai-memory auth login copilot` ou `COPILOT_GITHUB_TOKEN`; requer uma assinatura do Copilot. |
| `gemini` | `gemini-3.5-flash` | Opção hospedada pelo Google com um nível gratuito generoso. |
| `vertex` | `gemini-3.5-flash` | Os mesmos modelos Gemini via Vertex AI, faturados em um projeto do Google Cloud (créditos do Cloud são aceitos). Usa Application Default Credentials do `gcloud`; sem chave de API. |
| `bedrock` | `global.openai.gpt-6-luna` | Qualquer modelo de chat do Bedrock pela Converse API, faturado em uma conta AWS (créditos da AWS são aceitos). Usa uma chave de API do Bedrock em `AWS_BEARER_TOKEN_BEDROCK` e `AWS_REGION`; sem AWS SDK. |
| `opencode` | `mimo-v2.6-flash` | OpenCode Go ou Zen via `OPENCODE_API_KEY`. Go é o endpoint padrão; `AI_MEMORY_LLM_BASE_URL` seleciona o Zen. Defina `AI_MEMORY_LLM_MODEL` para um id fornecido pelo endpoint escolhido. |
| `openai-compat` | sem padrão | OpenRouter, Ollama, vLLM, LM Studio e outros endpoints compatíveis. |
| `openai-compat` + `AI_MEMORY_LLM_BASE_URL=https://openrouter.ai/api/v1` | sem padrão (recomendado: `anthropic/claude-haiku-4.5`) | Acesso hospedado a um amplo catálogo de modelos por meio de uma única chave. Veja [OpenRouter](#openrouter) abaixo e a comparação empírica em [`llm-provider-comparison.md`](llm-provider-comparison.md). |

`openai-oauth` armazena um token de atualização (refresh token) em `<data_dir>/auth.json` e comunica-se com
o backend de Responses do ChatGPT/Codex, não com `api.openai.com`. Para inícios rápidos
com Docker, execute `ai-memory auth login openai-oauth` com o wrapper para que o token
fique no mesmo volume `ai-memory-data` que o servidor.

`codex` é independente do `openai-oauth`: ele nunca copia credenciais para
o diretório de dados do ai-memory e nunca lê um token de atualização ou token de ID. Ele
lê apenas `tokens.access_token` e `tokens.account_id` de
`$CODEX_HOME/auth.json`, ou de `.codex/auth.json` na home da plataforma quando
`CODEX_HOME` não estiver definido ou estiver vazio. Cada requisição recarrega o arquivo. Um primeiro 401 pode
disparar uma recuperação serializada com `codex app-server --stdio` seguida por uma
nova tentativa; respostas 401 adicionais falham com uma dica de reautenticação. Substitua o
binário com `AI_MEMORY_CODEX_EXECUTABLE` quando `codex` não estiver no `PATH`.

```bash
export AI_MEMORY_LLM_PROVIDER=codex
export AI_MEMORY_LLM_MODEL=gpt-5.6-luna
export AI_MEMORY_LLM_REASONING_EFFORT=medium
ai-memory llm-test --provider codex --model gpt-5.6-luna --prompt "Reply with OK"
ai-memory llm-test --provider codex --model gpt-5.6-luna --structured --prompt "Return a short answer"
```

`cursor` usa o Cursor Agent já autenticado nesta máquina. Defina
`AI_MEMORY_LLM_PROVIDER=cursor`. O modelo padrão é `cursor-grok-4.6-high`
("Grok 4.6" em `agent --list-models`); qualquer outro id dessa lista funciona.
`AI_MEMORY_CURSOR_AGENT` substitui o binário. O provedor grava o prompt
em um espaço de trabalho temporário e chama `agent --print --mode ask --trust`. Ele
não passa `--yolo` nem `--force`: o texto de consolidação é conteúdo capturado não confiável,
e essas flags permitiriam a execução de ferramentas. A CLI do Cursor não tem
modo de JSON-schema, portanto o esquema trafega no prompt. A resposta é analisada
de forma tolerante (cercas de código e a prosa ao redor são removidas) e depois
desserializada no tipo esperado; nada a verifica em relação ao próprio esquema,
portanto um valor desserializado é aceito mesmo se violar uma restrição
que o serde não impõe. O processo do `agent` não herda o ambiente
do servidor. Ele recebe `PATH`, `HOME`, variáveis de usuário e localidade (`LANG`,
`LC_*`), diretórios temporários e XDG, `DBUS_SESSION_BUS_ADDRESS`, configurações
de proxy e CA, os padrões de processos do Windows e todas as variáveis `CURSOR_*`, de forma que
`AI_MEMORY_AUTH_TOKEN` e chaves de outros provedores nunca o alcancem. O espaço de trabalho
por chamada é criado no diretório temporário do sistema capturado na inicialização.

```bash
export AI_MEMORY_LLM_PROVIDER=cursor
export AI_MEMORY_LLM_MODEL=cursor-grok-4.6-high
ai-memory llm-test --provider cursor --model cursor-grok-4.6-high --prompt "Reply with OK"
```

`vertex` chama os mesmos modelos Gemini que `gemini`, por meio do Vertex AI em
vez do AI Studio. O consumo é faturado em um projeto do Google Cloud, de modo
que créditos do Google Cloud (avaliação gratuita, startups e créditos
promocionais) cobrem o uso; eles não cobrem o AI Studio. Não há chave de API. O
provedor usa Google Application Default Credentials, lidas dos mesmos locais em
que os SDKs do Google as procuram:

- `GOOGLE_APPLICATION_CREDENTIALS`, o caminho para um arquivo de chave de conta
  de serviço;
- caso contrário, o arquivo gravado por `gcloud auth application-default login`:
  `$CLOUDSDK_CONFIG/application_default_credentials.json`, senão
  `~/.config/gcloud/` (`%APPDATA%\gcloud\` no Windows).

`GOOGLE_CLOUD_PROJECT` define o projeto faturado. Sem ele, o ai-memory usa o
projeto indicado no arquivo de credenciais (`project_id` em uma chave de conta
de serviço, `quota_project_id` em um login do `gcloud`). `GOOGLE_CLOUD_LOCATION`
escolhe a região e usa `global` por padrão, onde ficam os modelos Gemini mais
recentes. O token de acesso é renovado antes de expirar e relido após um `401`,
portanto um novo login do `gcloud` entra em vigor sem reinicialização. Federação
de identidade de carga de trabalho, personificação de conta de serviço e o
servidor de metadados do GCE não são aceitos. O projeto precisa da API Vertex AI
ativada (`gcloud services enable aiplatform.googleapis.com`), e a conta precisa
do papel `roles/aiplatform.user`. Embeddings não mudam: `vertex` cobre apenas o
provedor de chat.

O wrapper Docker (`bin/ai-memory`, `bin/ai-memory.ps1`) repassa essas quatro
variáveis ao container auxiliar. Ele monta só o seu diretório home, então o
arquivo de chave e o diretório do `gcloud` precisam ficar dentro dele. No
Windows, defina `CLOUDSDK_CONFIG` como `%APPDATA%\gcloud` ao usar um login do
`gcloud`: sem isso, o auxiliar Linux procura em `~/.config/gcloud/`.

```bash
gcloud auth application-default login
export GOOGLE_CLOUD_PROJECT=my-project
export AI_MEMORY_LLM_PROVIDER=vertex
ai-memory llm-test --provider vertex --model gemini-3.5-flash --prompt "Reply with OK"
```

`bedrock` chama a
[Converse API](https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html)
do Amazon Bedrock em `bedrock-runtime`, o formato de requisição que funciona
para todos os modelos de chat que o Bedrock oferece. O consumo é faturado na
conta AWS dona da chave, então créditos da AWS cobrem o uso. A autenticação é
uma [chave de API do Bedrock](https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys.html)
em `AWS_BEARER_TOKEN_BEDROCK`, a variável que os SDKs da AWS leem, enviada como
`Authorization: Bearer`. Chaves de acesso, perfis e assinatura SigV4 não são
aceitos. Uma chave de curto prazo dura no máximo 12 horas e só funciona na
região em que foi criada; uma de longo prazo dura até a expiração definida.
Chaves de API só existem em
[algumas regiões](https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys-supported.html).

- `AWS_REGION`, senão `AWS_DEFAULT_REGION`, escolhe o host,
  `https://bedrock-runtime.<região>.amazonaws.com`. Não há região padrão: a
  construção do provedor falha com uma mensagem que cita `AWS_REGION`.
- `AI_MEMORY_LLM_BASE_URL` (`llm_base_url`) substitui esse host, para um
  endpoint FIPS (`https://bedrock-runtime-fips.us-east-1.amazonaws.com`) ou um
  endpoint de interface de VPC.
- `AI_MEMORY_LLM_MODEL` usa por padrão `global.openai.gpt-6-luna`, o GPT-6 Luna
  pelo perfil de inferência global entre regiões: o modelo de baixo custo da
  OpenAI para trabalho de alto volume, disponível em todas as regiões
  comerciais. O GovCloud não tem perfil global, então use um modelo `us-gov.`
  lá. Qualquer id de modelo (`amazon.nova-lite-v1:0`), perfil de inferência
  (`global.anthropic.claude-haiku-5-5`, `us.…`, `eu.…`) ou ARN de perfil de
  inferência que atenda a Converse também funciona. O
  [cartão do modelo](https://docs.aws.amazon.com/bedrock/latest/userguide/model-cards.html)
  lista os ids e as APIs de cada modelo. A identidade IAM por trás da chave
  precisa de `bedrock:InvokeModel` no perfil e, para os modelos da OpenAI, no
  projeto padrão da conta (`arn:aws:bedrock:<região>:<conta>:project/default`).

A saída estruturada usa uma única ferramenta `result`. Claude e Nova recebem
`toolChoice` forçado nela. A Converse rejeita a escolha forçada em todos os
outros modelos, então eles ficam em `auto` e podem responder com o JSON em
texto, que é interpretado da mesma forma. Modelos Claude que rejeitam
`temperature` diferente do padrão ou uma ferramenta forçada na API da
Anthropic recebem o mesmo tratamento aqui. `AI_MEMORY_LLM_REASONING_EFFORT` não
é enviado, nem o `reasoning_effort` de uma tarefa ou entrada de fallback, e os
embeddings não mudam: `bedrock` cobre apenas o provedor de chat. Em `[[llm_fallbacks]]`, `bedrock` lê a chave de `api_key_env` como
`anthropic`, e o host de `base_url`, senão da região.

```bash
export AWS_BEARER_TOKEN_BEDROCK=...        # Console do Bedrock > API keys
export AWS_REGION=us-east-1
export AI_MEMORY_LLM_PROVIDER=bedrock
ai-memory llm-test --provider bedrock --model global.openai.gpt-6-luna --prompt "Reply with OK"
```

Tanto `gemini` quanto `vertex` respeitam `AI_MEMORY_LLM_REASONING_EFFORT`
(`llm_reasoning_effort`): modelos Gemini 3 e Gemini 4 mapeiam o valor para
`generationConfig.thinkingConfig.thinkingLevel` (limitado aos níveis publicados
por modelo: `LOW`/`MEDIUM`/`HIGH`/`XHIGH` em `gemini-4-neon` e
`gemini-4-hydrogen`, `LOW`/`MEDIUM`/`HIGH` em `gemini-4-carbon`,
`gemini-4-argon`, `gemini-3.8-flash`, `gemini-3.7-flash` e `gemini-3.1-pro`,
`MINIMAL`/`LOW`/`MEDIUM`/`HIGH` em `gemini-3-flash`, `gemini-3.1-flash-lite`,
`gemini-3.5-flash`, `gemini-3.5-flash-lite` e `gemini-3.6-flash`, e
`LOW`/`HIGH` em `gemini-3-pro`), enquanto modelos Gemini 2.5 mapeiam para
`thinkingBudget` (`0` para `none` em 2.5 Flash / Flash-Lite, `1024` para
`minimal`/`low` e `none` em 2.5 Pro, `8192` para `medium`, `24576` para `high`
ou superior). Deixar `llm_reasoning_effort` indefinido mantém os padrões
atuais: `thinkingBudget: 0` em `gemini-2.5-flash` (incluindo `-lite`),
`gemini-3.5-flash` (não-lite) e `gemini-3.8-flash` (não-lite), e omitido nos
demais modelos para que o padrão do modelo seja usado. Defina
`llm_reasoning_effort = "low"` ao usar `gemini-4-hydrogen` ou `gemini-4-neon`
para consolidação ou auto-improve, evitando gastar o orçamento padrão `HIGH` de
pensamento em cada chamada. Para baixar o esforço de uma tarefa só, defina
`reasoning_effort` no perfil `[llm.<task>]` dela (veja
[esforço de raciocínio por tarefa](llm-provider-fallback.md#esforço-de-raciocínio-por-tarefa)). Tokens de pensamento contam dentro de
`maxOutputTokens`, portanto elevar o esforço em cargas estruturadas pode exigir
um orçamento de saída maior.

O modo `file` de armazenamento de credenciais do Codex é aceito. `auto` funciona apenas quando sua
credencial efetiva estiver presente em `auth.json`; credenciais somente de chaveiro (keyring) e efêmeras
não são lidas e produzem um erro acionável de arquivo de autenticação ausente.
O Docker não é configurado automaticamente: o executável do Codex, `CODEX_HOME`
e seu arquivo de credenciais devem existir todos no mesmo contêiner/ambiente que
o ai-memory.

`opencode` comunica-se com o gateway do OpenCode usando a chave `sk-...` de
`opencode.ai/auth`, lida apenas de `OPENCODE_API_KEY`; ele não recorre
a `LLM_API_KEY`. O padrão é o endpoint **Go**,
`https://opencode.ai/zen/go/v1`: uma assinatura com uma cota mensal
por modelo, em vez de cobrança por token. Defina
`AI_MEMORY_LLM_BASE_URL=https://opencode.ai/zen/v1` (ou `llm_base_url` em
`config.toml`) para o catálogo pago por token do **Zen**. Os ids de modelos são por
catálogo e escritos de forma simples (`mimo-v2.5`, `glm-5.3-flash`), não na
forma `opencode-go/<model>` que a configuração do cliente próprio do OpenCode usa. O padrão
embutido é `mimo-v2.6-flash`, servido pelo Go. Ao selecionar o Zen, defina
`AI_MEMORY_LLM_MODEL` para um modelo do catálogo dele, como `claude-sonnet-5-5`.
O provedor preserva o catálogo escolhido e não alterna produtos de faturamento
automaticamente. Modelos com Responses publicados, incluindo `gpt-5.6-luna` e
`gpt-6-luna`, usam `/responses`. A API de rede segue o catálogo selecionado:
`minimax-m3`, `minimax-m2.7` e `qwen3.8-max` usam `/messages` no Go e
Chat Completions no Zen. O `muse-spark-1.3-contributor` e o
`muse-spark-1.2-contributor` do Go usam `/responses`. Modelos Claude compatíveis e os demais
modelos Qwen mapeados usam `/messages`; os modelos restantes mantêm Chat Completions.
Alterar a URL base reseleciona o transporte e preserva o tempo limite (timeout), esforço
de raciocínio e cabeçalhos do operador. O Go é identificado por um caminho de URL terminando em
`/zen/go` ou `/zen/go/v1`, opcionalmente incluindo um endpoint completo;
URLs de proxy customizadas com outros caminhos usam o mapeamento do Zen.
Consulte os [Go endpoints](https://opencode.ai/docs/go/#endpoints) e
[Zen endpoints](https://opencode.ai/docs/zen/#endpoints) oficiais, cujas tabelas de origem
são [go.mdx](https://github.com/anomalyco/opencode/blob/dev/packages/web/src/content/docs/go.mdx)
e [zen.mdx](https://github.com/anomalyco/opencode/blob/dev/packages/web/src/content/docs/zen.mdx).
O provedor envia o
cabeçalho de correlação `x-opencode-session` solicitado pelo OpenCode, um id por operação
lógica, e seu próprio `User-Agent`; `AI_MEMORY_LLM_HEADERS` substitui
qualquer um deles. `AI_MEMORY_LLM_REASONING_EFFORT` e `AI_MEMORY_LLM_TIMEOUT_SECS`
aplicam-se como em qualquer outro provedor. `AI_MEMORY_LLM_PROVIDER` / `llm_provider`
também aceitam os aliases históricos `opencode-zen` e `opencode_zen` para o
mesmo provedor (`llm-test --provider` aceita apenas `opencode`); o endpoint é
escolhido pela URL base, não pelo alias.

```bash
export AI_MEMORY_LLM_PROVIDER=opencode
export AI_MEMORY_LLM_MODEL=mimo-v2.6-flash
ai-memory llm-test --provider opencode --model mimo-v2.6-flash --prompt "Reply with OK"
```

Para o Claude através do Zen:

```bash
export AI_MEMORY_LLM_PROVIDER=opencode
export AI_MEMORY_LLM_BASE_URL=https://opencode.ai/zen/v1
export AI_MEMORY_LLM_MODEL=claude-sonnet-5-5
ai-memory llm-test --provider opencode --model claude-sonnet-5-5 --prompt "Reply with OK"
```

<a id="openrouter"></a>
O [OpenRouter](https://openrouter.ai) é usado através do provedor genérico `openai-compat`,
a mesma estrutura usada por Ollama, vLLM e LM Studio. Não há um nome de provedor dedicado `openrouter`, e definir
`AI_MEMORY_LLM_PROVIDER=openrouter` falha na inicialização com
`AI_MEMORY_LLM_PROVIDER=openrouter is not one of anthropic|openai|gemini|openai-compat|...`.
Selecione-o apontando a URL base do compat para o OpenRouter e fornecendo sua
chave `sk-or-v1-...` através de `LLM_API_KEY`:

Um arquivo de ambiente funcional mínimo (coloque em `~/.config/ai-memory/openrouter.env`
ou no argumento `--env-file` do Docker):

```env
LLM_API_KEY=sk-or-v1-...

AI_MEMORY_LLM_PROVIDER=openai-compat
AI_MEMORY_LLM_BASE_URL=https://openrouter.ai/api/v1
AI_MEMORY_LLM_MODEL=deepseek/deepseek-v4-flash
AI_MEMORY_LLM_COMPAT_STRICT=true
# Set only when the endpoint defaults an omitted field to SSE:
AI_MEMORY_LLM_COMPAT_STREAM=false
```

Depois verifique:

```bash
ai-memory llm-test --provider openai-compat \
    --model deepseek/deepseek-v4-flash --prompt "Reply with OK"
```

`AI_MEMORY_LLM_COMPAT_STRICT=true` envia `response_format=json_schema` no estilo
OpenAI para cada chamada estruturada. Gateways hospedados modernos o respeitam;
alguns backends de modelos (DeepSeek entre eles) de outra forma envolvem sua saída JSON
em cercas markdown que o analisador tolerante do ai-memory precisa remover,
o que ocasionalmente descarta um campo. Defini-lo como `true` no nível do
arquivo de ambiente é mais seguro para a confiabilidade da consolidação. Desative-o
(`AI_MEMORY_LLM_COMPAT_STRICT=false`) apenas para o backend de um modelo específico
que rejeite explicitamente o formato restrito ao esquema.

`AI_MEMORY_LLM_COMPAT_STREAM` controla o campo `stream` nas requisições
de Chat Completions do `openai-compat`. Deixe-o indefinido para omitir o campo,
preservando o formato de requisição existente. Defina-o como `false` quando um endpoint
tornar Server-Sent Events o padrão para campos omitidos. Defini-lo como `true` é
rejeitado antes de qualquer requisição, pois esse transporte espera uma única resposta JSON
e não decodifica SSE. Use `false` ou deixe a configuração indefinida.

O arquivo `docker/.env.production.example` no repositório já vem com a configuração
do OpenRouter pré-preenchida, com `moonshotai/kimi-k2.6` como modelo de exemplo (veja as
gotchas abaixo para entender por que modelos de raciocínio não são elegíveis). Os IDs de modelos seguem
a convenção `provider/model` do OpenRouter. Não há um padrão embutido:
`AI_MEMORY_LLM_MODEL` é obrigatório, como é para todo endpoint `openai-compat`.

### Escolhendo um modelo

Para orientações sobre a seleção de LLMs, consulte
[`llm-provider-comparison.md`](llm-provider-comparison.md), onde o projeto
mantém seus próprios testes A/B de qualidade de consolidação, latência e custo. Essa comparação usa amostras de consolidação em inglês e aborda o
padrão recomendado (`anthropic/claude-haiku-4.5`), a alternativa mais barata
(`openai/gpt-5.4-mini`) e a observação de inelegibilidade de modelos de raciocínio; a
subseção do OpenRouter aqui se remete a ele em vez de duplicar as classificações.

Para cargas de trabalho dominadas por conteúdo que não seja em inglês, relatos da comunidade sugerem
que um embedder multilíngue de maior recall (por exemplo, `baai/bge-m3` via
provedor de embeddings `openai-compat`) melhora sensivelmente a qualidade da recuperação
em relação ao embedder local embutido que aceita apenas inglês. A configuração está
no parágrafo de embeddings abaixo.

O ai-memory aplica automaticamente os cabeçalhos de atribuição de app do OpenRouter
(`HTTP-Referer` e `X-Title`) sempre que a URL base apontar para
`openrouter.ai`, para que o tráfego do ai-memory seja creditado no painel de líderes
de apps do OpenRouter. `AI_MEMORY_LLM_HEADERS=HTTP-Referer=https://example.com,X-Title=my-app`
os substitui por operador. `AI_MEMORY_LLM_REASONING_EFFORT` é respeitado neste
caminho: hosts do OpenRouter recebem `reasoning: { effort, exclude: true }`.

A API de LLM/completions do OpenRouter é o que o ai-memory usa acima. Ela **não**
expõe de forma confiável um endpoint `/v1/embeddings` compatível com a OpenAI (historicamente
não tem exposto), portanto não presuma que a URL base do OpenRouter funcione para o embedder. Se uma
determinada implantação do OpenRouter oferecer um endpoint de embeddings, verifique se ele
responde no formato padrão de `/v1/embeddings` (faça um `curl` diretamente no endpoint)
antes de confiar nele. Se funcionar, configure o embedder através do caminho
openai-compat em vez do caminho openai, que tem uma cadeia de precedência de chaves
específica da OpenAI:

```bash
export AI_MEMORY_EMBEDDING_PROVIDER=openai-compat
export AI_MEMORY_EMBEDDING_BASE_URL=https://openrouter.ai/api/v1
export AI_MEMORY_EMBEDDING_MODEL=baai/bge-m3
export AI_MEMORY_EMBEDDING_DIM=1024
# LLM_API_KEY is reused automatically when EMBEDDING_API_KEY is unset on
# the openai-compat embedder path; no second key is required.
```

`AI_MEMORY_EMBEDDING_DIM` é obrigatório para embeddings openai-compat e deve
corresponder ao modelo. O sentence-transformer local embutido
(`AI_MEMORY_EMBEDDING_PROVIDER=local`, consulte [`local-embeddings.md`](local-embeddings.md))
evita a saída de dados hospedada (`all-MiniLM-L6-v2` por padrão, `bge-small-en-v1.5`
para maior revocação em inglês, ou `multilingual-e5-small` para wikis em outros
idiomas); para vetores multilíngues maiores, sirva `baai/bge-m3`,
`intfloat/multilingual-e5-large` ou similar em qualquer provedor que exponha um
endpoint real de `/v1/embeddings`.
Os dois endpoints continuam independentes, portanto definir apenas `AI_MEMORY_LLM_BASE_URL`
não redireciona os embeddings; defina `AI_MEMORY_EMBEDDING_BASE_URL` também.

> [!TIP]
> **`openai-compat` envia `X-Request-Id` em cada tentativa de chat.** Cada tentativa HTTP
> de uma operação lógica, incluindo o fallback do modo restrito para o tolerante,
> transporta o mesmo id de operação (um UUID v7 de 36 caracteres) no
> cabeçalho `X-Request-Id`, para que um gateway que o registre (por exemplo, como
> `req=<id>`) possa correlacionar cada tentativa da mesma operação e encaminhá-la
> ao motor (vLLM). Quem chama a operação (a invocação de consolidação
> ou a revisão de autoaprimoramento) gera o id do zero, e ele
> nunca é o id de sessão do agente, portanto um gateway nunca vê duas operações
> de uma sessão, ou uma execução retomada após falha, como uma só. A reentrada após falha é exatamente
> uma nova operação: uma reinicialização de processo ou uma nova reivindicação na fila gera um novo id
> para as chamadas que realiza. O provedor oficial `openai` e o `opencode` não
> enviam este cabeçalho; o `opencode` mantém seu próprio contrato de
> `x-opencode-session`. Como o ai-memory gerencia o cabeçalho no caminho `openai-compat`, uma
> estática entrada `x-request-id` em `AI_MEMORY_LLM_HEADERS` é recusada na
> inicialização para esse provedor; o valor dinâmico não deve ser mascarado ou
> duplicado.

> [!TIP]
> **O `openai-compat` também pode informar o que cada operação é.** Com
> `AI_MEMORY_LLM_REQUEST_METADATA_HEADERS=true` (`llm_request_metadata_headers
> = true`), cada tentativa de chat carrega, junto ao `X-Request-Id`:
>
> | Cabeçalho | Valor | Enviado quando |
> | --- | --- | --- |
> | `x-ai-memory-workload` | `consolidation`, `profile`, `dream`, `lint`, `auto-improve`, `experience`, `bootstrap`, `query-answer`, `rerank` ou `unspecified` | sempre |
> | `x-ai-memory-workspace` | nome do espaço de trabalho | a operação lê um espaço de trabalho |
> | `x-ai-memory-project` | nome do projeto | a operação lê um projeto |
> | `x-ai-memory-user` | nome de usuário | a operação age em nome de um usuário |
>
> Um gateway pode usá-los para atribuir custo ou aplicar um limite por carga de trabalho,
> projeto ou usuário. Um cabeçalho que a operação não consegue nomear com um único valor é omitido,
> nunca adivinhado: um lote de classificação de perfil que mistura frases de vários
> operadores não envia usuário, uma resposta de `memory_query` (cujas
> evidências abrangem projetos) não envia escopo, e a chamada de rerank envia apenas a
> carga de trabalho. Um valor que não é um valor de cabeçalho HTTP válido (um nome de
> projeto não ASCII, por exemplo) também é omitido. Os valores são identificadores,
> nunca conteúdo de página. A configuração vem desativada por padrão, apenas o `openai-compat`
> envia esses cabeçalhos (os provedores oficiais, o `opencode` e uma contingência para
> outro provedor nunca enviam), e os quatro nomes são recusados em
> `AI_MEMORY_LLM_HEADERS` para o `openai-compat`, com a configuração ativada ou não.
> A configuração vale para todo o servidor: uma entrada `openai-compat` em
> `llm_fallbacks` também envia os cabeçalhos ao próprio endpoint, portanto ative-a
> apenas quando todo endpoint `openai-compat` que você configurar puder ver os nomes do seu
> espaço de trabalho, projeto e usuário.

### Gateways com token rotativo

O `LLM_API_KEY` é lido uma única vez na inicialização, então um gateway cujo
bearer token é reescrito num arquivo (por uma CLI de login ou um agente de
segredos) exige reiniciar o servidor a cada rotação. Aponte `llm_api_key_file`
(`AI_MEMORY_LLM_API_KEY_FILE`) para o arquivo:

```toml
llm_provider = "openai-compat"
llm_base_url = "https://gateway.example.com/v1"
llm_model = "your-model"
llm_api_key_file = "/path/to/api-key"
```

A chave fica em cache após a primeira leitura. Num `401` o arquivo é lido de
novo, e a requisição é repetida uma vez só se a chave mudou; um arquivo que
ainda tem a chave recusada devolve o `401` sem segunda requisição.

### Contingência quando o crédito ou a cota se esgota

Uma cadeia `[[llm_fallbacks]]` ordenada passa para o próximo provedor diante de
uma falha transitória e também quando um provedor informa que a conta está sem
crédito, cota ou faturamento: o `400` "credit balance is too low" da Anthropic,
o `429 insufficient_quota` da OpenAI, um `402` do OpenRouter, um
`RESOURCE_EXHAUSTED` diário do Gemini, um `usage_limit_reached` do Codex ou um
`quota_exceeded` do Copilot. Um `401` de chave inválida comum não aciona a
contingência. O provedor esgotado fica de fora por `llm_quota_cooldown_secs`
(padrão 900). A próxima chamada depois disso o tenta de novo, então ele volta a
assumir assim que for recarregado.

```toml
llm_provider = "anthropic"
llm_model = "claude-sonnet-4-6"

[[llm_fallbacks]]
provider = "openai"
model = "gpt-5.4-mini"
api_key_env = "OPENAI_API_KEY"
```

`ai-memory status` então mostra `primary anthropic/claude-sonnet-4-6 exhausted
(credit/quota); using fallback openai/gpt-5.4-mini`. A regra completa, com os
sinais por provedor, está em
[`llm-provider-fallback.md`](llm-provider-fallback.md#exaustão-de-crédito-e-cota).

### Sondando o próprio provedor do servidor

`ai-memory llm-test` compila um provedor a partir da shell em que é executado. Esse é o
teste correto antes de colocar uma chave na configuração, e funciona com o servidor
inativo — mas é o teste incorreto quando o servidor roda em um contêiner ou em
outro host, porque as chaves existem lá e não na sua shell. Uma falha
como `building LLM provider` (sem chave) ou um `400 Please pass a valid
API key` do provedor não diz nada sobre o servidor nesse caso.

`ai-memory llm-test --server` solicita que o servidor execute a sondagem por conta própria, com seu
próprio provedor configurado, cadeia de fallback e chaves, e imprime o provedor,
modelo, latência e a classe do erro:

```bash
ai-memory llm-test --server
```

É a mesma sondagem que o painel de integridade e o comando `status` indicam quando uma chamada ao provedor
falha; ela executa um único prompt curto e fixo e não aceita `--provider`, `--model`,
`--prompt`, `--base-url` ou `--api-key`: um cliente não pode passar uma chave para o servidor
nem apontá-lo para outra URL. Em um servidor multiusuário, a rota é exclusiva do root, e
o corpo de erro do provedor é higienizado antes de ser impresso, para que uma chave que o provedor
tenha citado de volta nunca chegue ao seu terminal. Sem um provedor configurado, o
servidor responde `503` e informa isso.

### Segurança e cuidados importantes

- **Endereço de bind vs. publicação de porta.** Ao rodar dentro de um contêiner, o
  bind no nível de processo (`--bind 0.0.0.0:49374` ou similar) não decide
  quem pode alcançar a porta; a especificação de publicação do contêiner decide. `-p 127.0.0.1:49374:49374` restringe ao loopback no host;
  `-p 49374:49374` publica em todas as interfaces do host. Se a porta alguma vez
  for alcançável além do loopback, gere um bearer token primeiro:
  ```bash
  ai-memory generate-auth-token
  export AI_MEMORY_AUTH_TOKEN=<token>
  export AI_MEMORY_ALLOWED_HOSTS=<host,host,...>
  ```
  O servidor registra um aviso chamativo na inicialização sobre a exposição fora do loopback
  sem um token; trate-o como impeditivo. `AI_MEMORY_ALLOWED_HOSTS`
  protege contra DNS-rebinding. Espera-se que a terminação TLS fique à
  frente do processo; consulte [`docs/https-via-proxy.md`](https-via-proxy.md).
- **Higiene de segredos.** O arquivo de ambiente que contém `LLM_API_KEY` (e qualquer
  chave específica de provedor que você definir) deve ter permissão `chmod 600` e ficar fora de qualquer
  diretório que uma ferramenta de controle de versão veja. Se fizer backup de
  `~/.config/ai-memory/` (consulte [`docs/backup.md`](backup.md)), exclua
  o arquivo de ambiente. O script de exemplo e o `.gitignore` espelho fornecidos
  lá já excluem `*.env` por padrão.
- **Modelos baratos podem ter desvios (drift).** A consolidação por LLM grava páginas
  duráveis no wiki, portanto um modelo que ocasionalmente fabrique uma página com `kind: decision`
  para uma sessão que não tomou decisão alguma deixa uma página no wiki
  que o ai-memory tratará como evidência de primeira classe em leituras
  subsequentes. Este é um custo conhecido de usar um modelo menor / mais barato no
  prompt de consolidação. Faça verificações amostrais em
  `<data_dir>/wiki/<workspace>/<project>/decisions/` durante a primeira
  semana com um modelo novo em busca de páginas que você não reconhece; se alguma surgir,
  aumente o nível do provedor apenas para consolidação (mantenha o
  modelo mais barato para reranking de recuperação) ou desfaça a definição de
  `AI_MEMORY_LLM_PROVIDER` para recorrer ao caminho determinístico
  baseado em regras.
- **Modelos com sufixo `:free` utilizam uma cota compartilhada.** Qualquer id de modelo
  terminando em `:free` no OpenRouter é servido a partir de um pool compartilhado entre
  todos os usuários do nível gratuito, e não do orçamento pago do chamador. Quando esse
  pool se esgota, as requisições falham com um erro de limite de taxa
  (rate-limit) de pool compartilhado upstream. Eles servem para avaliação, mas não são confiáveis para
  produção; prefira um modelo listado com múltiplos provedores upstream em sua
  página no OpenRouter.
- **Modelos em modo de raciocínio são inelegíveis para consolidação.**
  A consolidação e o linting usam um contrato de saída em JSON estrito; modelos
  de raciocínio direcionam a maior parte de seu orçamento de tokens para raciocínio interno
  e travam além do teto de 300 s por requisição ou retornam strings
  vazias. `docs/install.md#llm-provider-tiers` contém a nota permanente "o que
  não recomendamos" listando esse padrão; o mesmo se aplica a
  qualquer modelo do OpenRouter sinalizado como variante de raciocínio/pensamento. Prefira
  um equivalente sem raciocínio para `AI_MEMORY_LLM_MODEL`.

`anthropic-oauth` acessa o mesmo endpoint `/v1/messages` que `anthropic`, mas
autentica com um bearer token OAuth em vez de uma chave de API. Execute
`claude setup-token` uma vez; ele imprime o token e não o salva em lugar nenhum, portanto
exporte-o você mesmo como `ANTHROPIC_OAUTH_TOKEN=<token>` (ou
`CLAUDE_CODE_OAUTH_TOKEN`) e defina `AI_MEMORY_LLM_PROVIDER=anthropic-oauth`. Nenhuma
`ANTHROPIC_API_KEY` é necessária. Os wrappers
do Docker encaminham qualquer um dos tokens pelo nome para comandos auxiliares de curta duração, como
`llm-test`; configure o contêiner do servidor de longa duração separadamente, conforme mostrado no
guia de instalação.

Para ambos os provedores da Anthropic, o ai-memory omite `temperature` para modelos Claude
4.7 e posteriores e Claude Mythos Preview porque esses modelos rejeitam
parâmetros de amostragem não padrão. O `llm-test` envia o mesmo valor representativo 0.2
que o pipeline normal antes que o provedor aplique essa regra de
compatibilidade.

`llm_temperature` (`AI_MEMORY_LLM_TEMPERATURE`) substitui esses valores por carga de trabalho
para todos os provedores, `llm-test` incluído, quando um endpoint aceita apenas
sua temperatura padrão. A regra do Claude acima ainda a descarta.

**⚠️ Não oficial e contrário às políticas de uso da Anthropic. Use por sua conta e risco;
isso pode fazer com que sua conta sofra limitação de taxa (rate-limit) ou seja banida. Veja
[o aviso em `docs/install.md`](install.md#anthropic-via-claude-subscription-oauth).**

A Anthropic atualmente recusa tokens de assinatura provenientes de aplicativos de terceiros
([legal e conformidade](https://code.claude.com/docs/en/legal-and-compliance)),
portanto espere que `anthropic-oauth` falhe em cada requisição, normalmente com
`provider error 429` e `rate_limit_error`, embora o mesmo token funcione
na CLI do `claude`. Esse 429 é uma recusa de política, não um limite de taxa real. Use
o provedor `anthropic` com uma chave de API do Anthropic Console, ou outro provedor
da tabela acima.

`copilot` armazena um token de usuário do GitHub no mesmo arquivo de autenticação, troca-o por um
token de API de curta duração do Copilot via `/copilot_internal/v2/token` do GitHub, e
usa o endpoint do Copilot Chat com cabeçalhos de integração `vscode-chat`. Você também
pode definir `COPILOT_GITHUB_TOKEN`, `GH_TOKEN` ou `GITHUB_TOKEN` no servidor.

> [!TIP]
> **Para os backends OAuth/assinatura, prefira um modelo pequeno e rápido** via
> `AI_MEMORY_LLM_MODEL` onde o backend permitir a escolha. O trabalho de LLM do ai-memory
> (consolidação, lint, exploração) consiste em sumarização, não em raciocínio complexo, logo um
> modelo da classe Haiku/mini é mais do que suficiente e muito mais suave nos limites de taxa
> da assinatura. Guarde os modelos de raciocínio de alto esforço para seu agente de código. Por backend:
> - `anthropic-oauth`: defina `claude-haiku-4-5`.
> - `openai-oauth` / `codex`: deixe o padrão do provedor (`gpt-5.5`). O
>   backend Codex/ChatGPT aceita apenas um conjunto reduzido de IDs de modelos definido pelo servidor
>   e rejeita outros (ex.: `gpt-5-mini`) com um 400 determinístico, portanto não
>   substitua o modelo aqui.
> - `copilot`: um id de classe mini como `gpt-5-mini` pode funcionar, mas o conjunto de modelos
>   aceitos pelo Copilot não é verificado. Verifique antes de confiar nele e volte
>   para o padrão caso o endpoint rejeite sua escolha.

> [!TIP]
> **A saída estruturada compatível com a OpenAI é restrita por esquema por padrão.**
> O ai-memory envia o JSON Schema de cada operação através de
> `response_format=json_schema`, o qual versões recentes do Ollama, vLLM, LM Studio e
> llama.cpp respeitam. Ele recorre ao analisador tolerante quando um
> endpoint rejeita explicitamente esse campo ou retorna um formato malformado. Defina
> `AI_MEMORY_LLM_COMPAT_STRICT=false` apenas para um endpoint incompatível.

O analisador tolerante remove invólucros `<think>`, `<thinking>`, `<analysis>` e
`<reasoning>` fora da resposta JSON e desempacota cercas Markdown.
Tags literais dentro de strings JSON permanecem intactas, para que resumos possam citar modelos de prompt
ou outro texto com tags. Respostas em texto estruturado da Anthropic usam as
mesmas regras de análise quando o provedor utiliza a escolha automática de ferramentas.

> [!TIP]
> **Motores locais capazes de raciocínio (vLLM / SGLang servindo modelos da
> classe Qwen3).** Tais motores gastam o orçamento de saída em uma etapa de raciocínio antes
> da carga útil estruturada e podem truncar o JSON no meio do objeto
> (`finish_reason = "length"`). Defina
> `AI_MEMORY_LLM_COMPAT_DISABLE_THINKING=true` para enviar
> `chat_template_kwargs: {"enable_thinking": false}` em cada requisição openai-compat
> para que o motor gaste o orçamento na carga útil. O parâmetro é
> opcional, apenas para openai-compat, e desativado por padrão: configurações existentes do vLLM / Ollama /
> LM Studio não são alteradas a menos que ele seja definido, e todos os outros provedores
> o ignoram. Quando o motor ainda assim truncar uma resposta estruturada, ou
> retornar HTTP 2xx com um `message.content` vazio, a chamada falha rapidamente
> com os erros terminais `truncated-response` / `empty-content`. Não há
> nova tentativa nem segunda chamada HTTP, e o texto de erro não transporta nenhum conteúdo
> de resposta.

Para modelos locais com contexto pequeno, configure ambos os limites de consolidação. O alvo
de entrada é dimensionado para o prompt renderizado completo, incluindo slot delimitado e
contexto da página atual mais o esquema de saída estruturada; o limite de saída é
enviado ao provedor. A soma deles deve caber na janela de contexto do modelo, com margem
adicional porque os tokenizadores dos provedores diferem:

```toml
[consolidation]
max_input_tokens = 10000
max_output_tokens = 1000
```

As variáveis de ambiente equivalentes são
`AI_MEMORY_CONSOLIDATION__MAX_INPUT_TOKENS` e
`AI_MEMORY_CONSOLIDATION__MAX_OUTPUT_TOKENS`. Falhas do provedor durante um
ponto de verificação automático PreCompact/PostCompaction recorrem à página determinística
baseada em regras; erros de admissão, armazenamento e escopo continuam falhando de forma fechada. Os
mínimos validados são 8.350 tokens de entrada e 1.000 tokens de saída no valor padrão de
`input_token_safety_margin` de 0.8; uma margem menor encolhe o orçamento de caracteres
e requer um alvo de entrada proporcionalmente maior. Para sessões longas cujas
observações excedam `max_input_tokens`, defina o opcional `chunk_input_tokens` (0
desativa, senão `>= 8.350` e `<= max_input_tokens`, ou
`AI_MEMORY_CONSOLIDATION__CHUNK_INPUT_TOKENS`) para dividir janelas cronológicas
em até 8 partes antes de fundir o resumo compilado da sessão e as páginas
extraídas da wiki.

Todo provedor de chat limita cada requisição de conclusão em 300 segundos
(`AI_MEMORY_LLM_TIMEOUT_SECS` para substituir, ou `llm_timeout_secs = 900` no
config.toml; a rápida atualização de token do openai-oauth mantém o teto padrão).
O padrão tolera que um motor local carregue a frio um modelo grande; gateways hospedados
lentos cujas conclusões longas excedem o teto falham em todas as requisições com
`http: error sending request`, portanto aumente o valor lá em vez de assistir à
consolidação esgotar suas tentativas.

O reranking é opcional e desativado por padrão. Com um provedor de LLM configurado,
`AI_MEMORY_RERANKER=llm` faz com que chamadas a `memory_query` de projeto e de escopo explícito
busquem a mais na etapa híbrida, fundam escopos e façam no máximo uma chamada de LLM
para reordenar os melhores candidatos. Isso pode promover uma página relevante que o
RRF classificou abaixo do corte solicitado, ao custo de latência e consumo de LLM. A
requisição envia a consulta mais no máximo 30 títulos de páginas e trechos de busca delimitados
ao provedor configurado; todos os valores são codificados em JSON e tratados como
dados não confiáveis. Um tempo limite esgotado, erro do provedor ou conjunto de pontuações incompleto/inválido
preserva a ordem normal. O tempo limite é de 20 segundos por consulta; aumente-o com
`AI_MEMORY_RERANK_TIMEOUT_SECS` (ou `rerank_timeout_secs` em `config.toml`)
quando um provedor lento ou uma cadeia de fallback precisar de mais tempo para responder. Para dar menos trabalho ao reranker,
reduza `AI_MEMORY_RERANK_OVERFETCH` (ou `rerank_overfetch`): ele pontua essa quantidade de
candidatos por resultado pedido, `3` por padrão e `1` no mínimo, e o número de resultados
retornados não muda. Um conjunto menor pode deixar de fora uma página relevante em posição mais baixa.
Com `explain=true`, `timings.rerank_candidates` informa quantos foram selecionados. `global=true` e ocorrências
suplementares de preferências globais mantêm sua classificação existente sem RRF. Chamadas simultâneas de LLM em todo o servidor compartilham `llm_max_concurrent` (`AI_MEMORY_LLM_MAX_CONCURRENT`, padrão `4`, limitado a `1..=64`); quando `>= 2`, o escalonador reserva um slot de primeiro plano para `rerank` e `query-answer` para que consolidação ou lint em segundo plano não bloqueiem consultas interativas, e chamadas saturadas de `rerank` mantêm sua classificação local sem aguardar.

Por padrão o reranker LLM pede um objeto `{"candidate": n, "relevance": x}`
por candidato. `rerank_llm_format = "array"` (ou
`AI_MEMORY_RERANK_LLM_FORMAT=array`) pede em vez disso um número por candidato,
na ordem em que os candidatos são numerados, `{"scores": [0.1, 0.9, 0.3]}`, o
que faz o modelo gerar menos tokens. O prompt, a escala `[0, 1]` e os candidatos
enviados continuam os mesmos. Um valor só pode ser associado ao seu candidato
pela posição, então uma resposta com valores a menos ou a mais, ou com qualquer
valor fora de `[0, 1]`, é rejeitada inteira e a consulta mantém a ordem anterior
ao rerank. A opção é opt-in enquanto sua qualidade não foi medida: um array bem
formado ainda pode ordenar os candidatos errado, então compare-o nas suas
próprias consultas antes de depender dele. Os outros rerankers a ignoram e
registram um aviso na inicialização.

`reranker = "decisions-choice"` (ou `AI_MEMORY_RERANKER=decisions-choice`) envia uma requisição tipada `POST /v1/decisions` à OpenAI para cada consulta elegível. Requer `OPENAI_API_KEY` pelo resolvedor de autenticação existente e um `llm_model` explícito, sem precisar de provedor generativo. A requisição contém uma pergunta Choice sobre os IDs candidatos, com os mesmos orçamentos de consulta/título/trecho e limite de 30 candidatos (corpo limitado a 64 KiB e resposta a 1 MiB). Tempos esgotados, recusas, erros HTTP e probabilidades malformadas mantêm a ordem local, sem novas tentativas ou redirecionamentos. A chave vai apenas para `https://api.openai.com:443`; `llm_base_url` pode selecionar uma origem IP HTTP de loopback para testes (sem cabeçalho Authorization), ignorando configurações herdadas de proxy. Como probabilidades Choice expressam competição relativa dentro do conjunto candidato e não relevância calibrada, deixe `min_relevance` indefinido globalmente, nos marcadores de projeto e nas chamadas individuais com este backend. Para um endpoint externo de avaliação, consulte o [adaptador Jev](jev-reranker-adapter.md).

Para chegar ao Decisions por um gateway, adicione uma tabela [`[rerank_endpoint]`](../config-properties.md#rerank_endpoint) com a `url` completa do gateway, o `model` (ou apelido) a pedir e `api_key_env`, o nome da variável com a credencial do gateway. A URL é usada como está, caminho incluído, e precisa ser `https`, ou `http` para um IP de loopback; `api_key_env` é obrigatório, exceto para um IP de loopback. Nesse caminho só a credencial nomeada é enviada, `OPENAI_API_KEY` e `llm_model` não são lidos, e uma resposta com um modelo diferente do apelido pedido é aceita (gateways resolvem apelidos) e registrada no log em nível debug. Sem a tabela nada muda: a chave continua indo só para `https://api.openai.com:443` e o modelo da resposta precisa ser igual a `llm_model`.

`reranker = "gemini-decisions"` (ou `AI_MEMORY_RERANKER=gemini-decisions`) envia uma requisição tipada `POST /v1beta/decisions` para a Gemini Developer API (`https://generativelanguage.googleapis.com:443`) usando `gemini-decision-1` e `GEMINI_API_KEY` (ou `GOOGLE_API_KEY`) no cabeçalho `x-goog-api-key`, sem precisar de provedor generativo nem ler `llm_model` ou `llm_base_url`. Para enviar outro modelo nesse caminho direto, defina [`gemini_decisions_model`](../config-properties.md) (ou `AI_MEMORY_GEMINI_DECISIONS_MODEL`), por exemplo `gemini_decisions_model = "gemini-decision-2"`: o Google serve o [`gemini-decision-2`](https://aistudio.google.com/docs/models/gemini-decision-2) no mesmo endpoint, com o mesmo [formato de requisição](https://aistudio.google.com/docs/decisions-api#request) e o [mesmo preço](https://blog.google/innovation-and-ai/models-and-research/gemini-models/gemini-decision-2/) por token de entrada. O valor vai no campo JSON `model` e é conferido na inicialização (de 1 a 128 letras ASCII, dígitos, `.`, `-` ou `_`); destino, credencial e regras de loopback não mudam. As [notas de migração](https://aistudio.google.com/docs/decisions-api#calibration-migration) do Google dizem que os dois modelos calibram probabilidades e confiança de modo diferente, então reajuste `min_relevance` com as suas próprias consultas depois da troca. O Vertex AI não expõe a Decisions API; apenas a Gemini Developer API (`v1beta/decisions`) é suportada diretamente. Cada consulta elegível envia uma entrada JSON compartilhada (`query` e candidatos numerados a partir de 1 com títulos e trechos limitados, sem enviar IDs internos de versão de página) e até 30 perguntas `score` de 4 níveis em paralelo (`c1`..`cN`) avaliadas em uma única passagem com zero tokens de saída. Cada pontuação esperada em `[0, 3]` é normalizada para `[0, 1]` dividindo por `3.0`, gerando relevâncias calibradas por candidato compatíveis com `min_relevance`. O adaptador aplica os mesmos limites de 64 KiB na requisição e 1 MiB na resposta, `rerank_timeout_secs`, slot de LLM de primeiro plano, telemetria da carga `rerank` (contabilizando `usage.total_input_tokens` validado e `0` tokens de saída mesmo quando `prompt_feedback.block_reason` bloqueia o prompt ou uma resposta vem malformada), desvio de proxy, ausência de retentativas com a mesma chave e recusa de redirecionamentos do Decisions Choice. Para usar um gateway, configure [`[rerank_endpoint]`](../config-properties.md#rerank_endpoint): a URL é usada como escrita em `https` (ou `http` para IP de loopback) e apenas a credencial nomeada em `api_key_env` (mais as chaves que `gemini_decisions_api_key_envs` lista) é enviada em `x-goog-api-key` (`GEMINI_API_KEY` e `GOOGLE_API_KEY` nunca são substituídas). Nesse caminho vale `rerank_endpoint.model`, e um `gemini_decisions_model` deixado na configuração é ignorado com um aviso na inicialização. Para acrescentar chaves de API que assumem a busca quando uma delas está limitada, recusada ou falhando, liste as variáveis de ambiente delas em [`gemini_decisions_api_key_envs`](../config-properties.md#top-level-keys); elas vêm depois de `GEMINI_API_KEY`/`GOOGLE_API_KEY` no caminho direto, ou depois de `rerank_endpoint.api_key_env` num gateway, que passa a ser obrigatório. As buscas se revezam: a busca *n* vai para a chave ativa *n*, voltando ao início. Quando uma chave responde `429`, informa cota esgotada (em qualquer status), é recusada (`401`, `403` ou um `400` cujo corpo aponta chave inválida ou expirada ou `FAILED_PRECONDITION`, um pré-requisito do projeto não atendido, como faturamento desativado) ou falha com `5xx` ou erro de conexão, a mesma busca passa para a próxima chave, até uma responder, todas as chaves ativas serem tentadas ou `rerank_timeout_secs` acabar; esse prazo vale para a busca inteira, não para cada tentativa, e, esgotado, a ordem fundida é mantida. A chave que falhou fica de fora pelo tempo do cabeçalho `Retry-After` ou do `RetryInfo` do Google, entre 30 segundos e uma hora, ou por `llm_quota_cooldown_secs` (estendido por uma dica maior) quando está sem cota ou foi recusada. Qualquer outro `400` encerra a busca na hora, porque outra chave não conserta uma requisição malformada. Uma chave de fora é pulada; quando todas estão de fora, a busca não envia nada e mantém a ordem fundida. Uma chave única nunca é posta de lado, então se comporta como sem a lista. Cada busca continua ocupando um slot de primeiro plano e registrando uma chamada na carga `rerank`, não importa quantas chaves tente; cada chave posta de lado é registrada em WARN só pela posição (`key_position=0` é a chave primária, `1` o primeiro nome da lista), nunca pelo valor. Os cooldowns ficam em memória e zeram ao reiniciar.

`reranker = "rerank-api"` (ou `AI_MEMORY_RERANKER=rerank-api`) envia um `POST` por consulta elegível à URL que `[rerank_endpoint]` nomeia, no formato documentado pela API de rerank v2 da Cohere: `{"model", "query", "documents", "top_n"}`, em que cada documento é o título e o trecho limitados e `top_n` é o tamanho do conjunto. Jina, vLLM (`/rerank`, `/v1/rerank`, `/v2/rerank`) e OpenRouter (`/api/v1/rerank`) aceitam o mesmo formato; a API própria da Voyage e o `/rerank` nativo do Text Embeddings Inference usam outros nomes de campo. `results[].index` e `results[].relevance_score` da resposta viram as pontuações. A Cohere documenta `relevance_score` como normalizado em `[0, 1]`, então `min_relevance` funciona com ele; uma pontuação fora dessa faixa (logits brutos de um modelo servido sem a ativação sigmoide), ou um índice ausente, duplicado ou fora da faixa, faz a chamada falhar e mantém a ordem local. A tabela exige `url` e `model`; `api_key_env` é obrigatório, exceto para um IP de loopback, e a chave de outro provedor nunca é usada no lugar. O adaptador usa os mesmos limites de requisição, o teto de 1 MiB na resposta, `rerank_timeout_secs`, o slot de LLM de primeiro plano, a telemetria da carga `rerank`, o desvio de proxy e a recusa de redirecionamentos do Decisions Choice.

`reranker = "local"` (apelido `"hs-rerank-1"` ou `AI_MEMORY_RERANKER=local`) executa no processo em CPU, via Candle seguro, o cross-encoder multilíngue `hindsight-ai/hs-rerank-1` (MIT, 114M parâmetros, ModernBERT em `en`, `es`, `fr`, `de`, `pt`, `ja`, `ko` e `zh`, fixado na revisão `6bc7caf42bfcd5873ed76309cd0785cb1f550f51`). Não requer chave de API, provedor generativo nem saída de dados. Quando ativado, `ai-memory serve` baixa o pacote de ~250 MB (`model.safetensors`, `tokenizer.json`, `config.json`) uma única vez em `<data_dir>/models/hs-rerank-1/` e verifica os três digests SHA-256 em memória antes de construir o modelo; hosts offline podem posicionar os três arquivos fixados diretamente lá, enquanto o padrão `reranker = unset` não baixa nada. Cada par `(query, title + snippet)` usa os mesmos orçamentos de bytes de `llm` (`1.000` / `200` / `600` bytes, limitado a `1.024` tokens) e produz uma pontuação sigmoide calibrada em `[0, 1]` compatível com `min_relevance` (`123 ms` de mediana para 10 candidatos e `208 ms` para 20 candidatos em CPU AMD Ryzen 9 7950X3D). Chamadas são registradas na linha `rerank` e no anel `recent_runs` mesmo sem provedor generativo configurado.

## Telemetria de carga de trabalho

`ai-memory status --json` (a resposta protegida por root de `GET /admin/status`)
inclui `providers.llm_workloads` sempre que um provedor generativo estiver configurado ou após uma chamada direta a Decisions Choice, Gemini Decisions, `rerank-api` ou ao reranker local, junto com `providers.llm_scheduler` (capacidade de slots, contagens em andamento de primeiro/segundo plano e eventos de saturação) e o anel delimitado de 50 entradas `providers.recent_runs` (também exibido em `/web/health`). Choice, Gemini Decisions, `rerank-api` e `reranker = "local"` registram suas chamadas na linha `rerank` existente mesmo sem provedor generativo. Uso validado informado continua contabilizado quando a resposta é recusada ou inválida; um envelope de modelo ou uso inválido não fornece contagem confiável de tokens. Os
rótulos fechados são `unspecified`, `consolidation`, `rerank`, `auto-improve`,
`bootstrap`, `query-answer`, `lint`, `profile`, `dream` e `experience`.
Cada linha informa chamadas durante a vida útil do processo, sucessos e erros, latência
total/máxima, limites superiores de p50/p95 em intervalos fixos, último resultado e contagem de tokens. Os
contadores são locais ao processo e reiniciados na reinicialização; o servidor constrói o invólucro
do provedor configurado uma vez na inicialização e não tem recarregamento de provedor em tempo de execução.
`providers.llm_workloads_started_ms` fornece a hora Unix em milissegundos de quando
os contadores iniciaram (nulo quando nenhum provedor de LLM estiver configurado). Uma janela é a
diferença entre dois snapshots com o mesmo `llm_workloads_started_ms`. Uma
reinicialização, incluindo uma por mudança de configuração, inicia um novo valor, portanto
fecha um segmento, e uma janela que abrange reinicializações soma seus segmentos.

`estimated_input_tokens` e `estimated_output_tokens` usam uma estimativa deliberadamente
grosseira de quatro caracteres por token para que chamadas estruturadas e normais permaneçam
comparáveis. `reported_input_tokens` e `reported_output_tokens` contam apenas
respostas para as quais o provedor forneceu o consumo (usage); `usage_reported_calls` exibe
essa cobertura. Para saídas estruturadas, os contadores usam o consumo informado
na resposta que forneceu o JSON decodificado. Um zero explícito conta como consumo
informado. Provedores que retornam apenas texto, como o Cursor Agent, contribuem
somente para as estimativas.

A telemetria não armazena prompt, conclusão, escopo, projeto ou rótulo fornecido pelo
chamador. Uma cadeia de fallback é medida como uma invocação de interface de provedor, não
como uma chamada por tentativa de candidato interno; uma nova tentativa do chamador externo é outra
invocação. O rótulo da carga de trabalho em si nunca seleciona um provedor ou modelo. Uma
tarefa usa seu próprio provedor e cadeia de fallback apenas quando a configuração declarar um
perfil `[llm.<task>]` para ela (consulte `config.default.toml`); todas as outras tarefas
usam o provedor global e sua cadeia de fallback. `[[llm_fallbacks]]`, `[llm.<task>]`
e `[[llm.<task>.fallbacks]]` também aceitam um mapa opcional `headers` sobreposto sem
distinção de maiúsculas/minúsculas sobre `llm_headers` global para roteamento em
gateways ou cabeçalhos customizados de autenticação, e um `reasoning_effort`
opcional que substitui `llm_reasoning_effort` naquela cadeia de tarefa ou
candidato.

Embeddings são opcionais e separados do provedor de LLM. Defina
`AI_MEMORY_EMBEDDING_PROVIDER=openai`, `voyage`, `google`/`gemini`,
`openai-compat` ou `copilot` quando quiser recuperação vetorial além da
recuperação por FTS5 + entidade + vizinhos do grafo. `openai-compat` destina-se a motores
auto-hospedados (Ollama, LM Studio, vLLM): não requer chave de API e exige explicitamente
`AI_MEMORY_EMBEDDING_BASE_URL`, `AI_MEMORY_EMBEDDING_MODEL` e
`AI_MEMORY_EMBEDDING_DIM`. O opcional `EMBEDDING_API_KEY` credencia apenas
o embedder e é verificado antes de `OPENAI_API_KEY` e `LLM_API_KEY`, de modo que os
embeddings podem rodar em um provedor diferente do LLM. Como os dois
endpoints são independentes, `AI_MEMORY_LLM_BASE_URL` redireciona apenas o LLM;
defina `AI_MEMORY_EMBEDDING_BASE_URL` também ou o tráfego de embeddings continuará indo
para o endpoint padrão do provedor de embeddings. Tanto o caminho exclusivo por FTS
quanto o híbrido aplicam o mesmo ajuste delimitado de autoridade de página após a geração
de candidatos; os embeddings melhoram o recall de relevância, mas não decidem qual fonte
é canônica.

Quando uma chave fica sem crédito ou atinge o limite de taxa, o embedder pode passar
para chaves reserva do mesmo provedor: liste os nomes das variáveis de ambiente delas em
`embedding_fallback_api_key_envs`. Os vetores mantêm a mesma identidade
`{provider, model, dim}`, então nada é reprocessado. Veja
[Fallback de chave de API dos embeddings](llm-provider-fallback.md#fallback-de-chave-de-api-dos-embeddings).

O Google descontinuou o `gemini-embedding-2-preview` em 6 de novembro de 2026 e
encaminha as chamadas dele para o `gemini-embedding-2`, que documenta como o
mesmo espaço de embeddings: "no other code changes or vector re-indexing are
needed" ([página do modelo](https://aistudio.google.com/docs/models/gemini-embedding-2-preview)).
Defina `embedding_model = "gemini-embedding-2"`. Na partida seguinte o servidor
regrava para o nome novo, numa transação, o rótulo dos vetores gravados sob o
nome preview com o mesmo provedor e a mesma dimensão, e registra quantos mudou;
nada é reprocessado. Um armazenamento que uma versão anterior já tinha
reprocessado em parte sob o nome novo converge do mesmo jeito. Enquanto o nome
preview continuar configurado, a partida registra um aviso com o nome que o
substitui. A regravação só vai de um nome descontinuado para o sucessor que o
Google documenta; qualquer outra troca de modelo continua exigindo reprocessar.

Modelos de embedding assimétricos, treinados com uma instrução diferente para
consultas e para o texto que está sendo indexado, precisam que essa instrução seja adicionada ao
próprio texto; o formato de rede de `/v1/embeddings` compatível com a OpenAI não possui campo
para isso. `AI_MEMORY_EMBEDDING_QUERY_PREFIX` e
`AI_MEMORY_EMBEDDING_DOCUMENT_PREFIX` (aplicados apenas pelos embedders `openai` e
`openai-compat`) são prefixados aos textos da consulta e do documento,
respectivamente, antes do truncamento existente, de modo que um corpo longo continue sendo
truncado no mesmo limite geral de entrada com o prefixo incluído. Ambos ficam
vazios por padrão (nenhuma mudança de comportamento quando não definidos) e não sofrem trim, de modo
que o espaço final definido pelo publicador é preservado com exatidão. Por exemplo, o
[`nvidia/Nemotron-3-Embed-1B-BF16`](https://huggingface.co/nvidia/Nemotron-3-Embed-1B-BF16) da NVIDIA
(2048-dim, servido localmente via vLLM/`openai-compat`) especifica
`"query: "` para consultas e `"passage: "` para documentos segundo seu cartão de modelo:

```toml
embedding_provider = "openai-compat"
embedding_model = "nvidia/Nemotron-3-Embed-1B-BF16"
embedding_base_url = "http://localhost:8000/v1"
embedding_dim = 2048
embedding_query_prefix = "query: "
embedding_document_prefix = "passage: "
```

Modelos E5 base (`intfloat/e5-base-v2`, `e5-large-v2`, E5 multilíngue, …)
usam a mesma convenção `"query: "` / `"passage: "`. Variantes E5 ajustadas por instrução
e Qwen3-Embedding precisam, em vez disso, de uma string de instrução de tarefa **apenas
no lado da consulta** (seus documentos são incorporados de forma simples, sem prefixo
de documento), e os dois usam **espaçamentos exatos diferentes**, confirmados em
cada cartão de modelo:

- `intfloat/e5-mistral-7b-instruct`:
  `embedding_query_prefix = "Instruct: {task description}\nQuery: "`, com um
  espaço final após `Query:`.
- `Qwen/Qwen3-Embedding-0.6B` (e os outros tamanhos do Qwen3-Embedding):
  `embedding_query_prefix = "Instruct: {task description}\nQuery:"`, com **nenhum**
  espaço final; o texto da consulta segue os dois-pontos diretamente.

Preencha sua própria descrição de tarefa em `{task description}`, deixe
`embedding_document_prefix` indefinido para ambos e não copie a string exata
de um modelo para o outro. A diferença no espaço final foi
especificada pelo publicador, não é um erro de digitação.

Alterar apenas `embedding_query_prefix` nunca exige novo embedding: apenas
`embedding_document_prefix` é incorporado à identidade armazenada do embedding
(um valor não vazio altera o que o `ai-memory` trata como a trinca atual
`{provider, model, dim}` para os vetores daquela página), de modo que uma alteração
no prefixo de documento faz com que `memory_query` deixe de coincidir com os vetores antigos e a
próxima passagem de `ai-memory embed` (agendada ou manual) os gere novamente
automaticamente, sem `--force`. `--force` continua útil para
gerar novamente todos os embeddings imediatamente em vez de esperar pelo preenchimento retroativo agendado,
ou para forçar uma nova geração por uma razão que a trinca isoladamente não
captura (por exemplo, ajustes no tokenizador ou quantização do servidor vLLM).

`AI_MEMORY_EMBEDDING_PROVIDER=copilot` reutiliza o mesmo login Copilot OAuth que
o provedor de LLM `copilot` (`ai-memory auth login copilot` ou
`COPILOT_GITHUB_TOKEN`/`GITHUB_COPILOT_API_TOKEN`), sem nenhuma chave de API separada.
Seu padrão é o modelo `text-embedding-3-small`, dim 1536, e chama o endpoint
`/embeddings` do Copilot seguindo o mesmo contrato compatível com a OpenAI que o Copilot
documenta para chat. O formato exato desse endpoint não é coberto por um teste
ativo contra o Copilot aqui; trate-o como necessitando de um teste de fumaça com o Copilot real
antes de confiar nele em produção.

`AI_MEMORY_EMBEDDING_PROVIDER=local` não necessita de chave e de nenhum servidor:
embeddings de sentenças rodam no próprio processo (Rust puro `all-MiniLM-L6-v2`
por padrão, `intfloat/multilingual-e5-small` / `multilingual-e5-small` para wikis
em outros idiomas, ou `BAAI/bge-small-en-v1.5` / `bge-small-en-v1.5` para maior
revocação em inglês; todos 384-dim), com o modelo baixado uma vez em
`<data_dir>/models/` sob checksums fixos; consulte
[`docs/local-embeddings.md`](local-embeddings.md).

Consulte [`docs/install.md#llm-provider-tiers`](install.md#níveis-de-provedor-llm)
para variáveis de ambiente e exemplos de Ollama e OpenRouter, e
[`docs/llm-provider-comparison.md`](llm-provider-comparison.md)
para a comparação empírica de modelos.
