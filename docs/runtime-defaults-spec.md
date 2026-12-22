# 기본값이 실제로 무엇인지 보여 주기

상태: 확정 (요청 229, head). design-check가 코드와 대조했고(230), qa-lead가 조건부 통과를 줬어요(231, 반드시 고칠 것 6개 반영, 다시 검토하지 않음).
구현 상태: 백엔드(2·4·5장) 완료, 3장 화면 완료(e7d9742). 3.7의 "걸린 사건 남겨 두기"와 3.4의 프로젝트 모델 접미사 강도도 완료(요청 328, 답장 규칙 3단계 앱 단위와 함께). main의 650e9d4(`src/runtime/defaults.rs`, `src/runtime/defaults_read.rs`, `src/runtime/tools.rs`의 `list_peers`, `src/mcp.rs`의 도구 설명)에 맞춰 2·5장을 고쳤어요(요청 299).
범위: 개요 설정의 `기본 모델` 카드, 에이전트 설정의 모델·강도 칸, 캔버스 노드 카드, `list_peers`, 한도 판정(`model_family`).
하지 않을 일: CLI에 넘기는 인자 바꾸기(4장의 Codex 결정 포함), 설정 파일에 쓰기, Antigravity의 기본 모델 추측.

## 0. 지금 상태 (코드 기준)

- 에이전트가 쓰는 값은 에이전트 설정 → 프로젝트 기본값(`Graph::default_models`, `default_efforts`) → 그다음 순서로 정해져요(`model_for`, `effort_for`, model.rs:684–697). 둘 다 비면 `""`이에요.
- Claude는 `""`이면 `--model`, `--effort`를 넘기지 않아요(cli.rs:370). 그래서 백엔드 PC의 Claude 설정을 따라요.
- Codex는 `""`이면 앱이 `-m gpt-6.1-sol`을 넘겨요(`Runtime::default_model`, model.rs:59). Codex 설정의 `model`은 무시돼요. 강도는 넘기지 않아서 Codex 설정의 `model_reasoning_effort`를 따라요.
- Antigravity는 모델이 비면 아무것도 넘기지 않아요. 강도는 모델 id 끝(`-low`…)으로만 정해져서, 모델이 비어 있거나 끝에 강도가 없는 모델이면 강도를 골라도 효과가 없어요(`agy_model_with_effort`, capabilities.rs:32).
- 화면 문구:
  - 카드(sidebar.rs:695): `CLI 기본값`, `기본 강도`
  - 에이전트 칸(sidebar.rs:1458–1459): `기본값 · {프로젝트 기본값}` 또는 `기본값`, `기본 · {강도}` 또는 `기본 강도`
  - Antigravity 모델 id에 강도가 붙어 있으면 강도 칸의 빈 값 글은 `기본 · {접미사}`로 바뀌어요(sidebar.rs:2573).
  - Codex 목록 함수는 첫 항목을 `기본값 (gpt-6.1-sol)`로 만들지만(model.rs:139), 화면의 `model_effort_dropdowns`가 그 글을 위 글로 덮어써요(sidebar.rs:2591). 그래서 이 글은 화면에 보이지 않아요.
- 캔버스 노드 카드는 모델 id를 그대로 보여 줘요(`Claude · opus`, canvas.rs:1341).
- 에이전트 설정의 프로필 한 줄(sidebar.rs:1476)은 앱 프로세스에서 `node_profile`을 직접 불러요.
- `list_peers`의 `model`, `effort`는 `model_for`, `effort_for` 그대로라서 기본값이면 빈 문자열이에요(tools.rs:77).
- `model_family`(blocks.rs:81)는 Claude 모델이 비면 계열을 몰라요. 그래서 설정이 opus여도 Opus 주간 한도가 그 에이전트를 막지 않아요.
- 백엔드의 `/api/health`는 CLI마다(`RuntimeHealth`) 그리고 노드마다(`WorkdirHealth{graph_id, node_id, path}`) 정보를 이미 보내요.

## 1. 결정 요약

| 질문 | 결정 |
|---|---|
| 1. 표시 | 기본값을 고른 칸에도 실제 값을 붙여요. 카드에는 `CLI 설정 · Opus`와 `기본 · xhigh`, 에이전트 칸에는 `기본값 · Opus`와 `기본 · xhigh`예요. 모르면 지금 글(`기본 강도`)이나 `CLI가 정함`을 써요. |
| 2. 출처 | 툴팁에 어디에서 읽었는지 한 줄로 적어요. 백엔드 PC 기준이고, 원격이면 머신 이름을 앞에 붙여요. |
| 3. Codex 모순 | **동작은 그대로 두고 이름을 바로잡아요**: `앱 기본값 · gpt-6.1-sol`. 아래 4장에 이유가 있어요. |
| 4. 알 수 없음 | 모델은 `CLI가 정함`, 강도는 지금 글 `기본 강도`예요(칸이 좁아서요). Antigravity 강도는 `모델에 따름`이고, 모델이 비어 있거나 강도 변형이 없는 모델이면 고를 수 없어요. |
| 5. 노드 카드와 `list_peers` | 둘 다 실제 값을 넣어요. `list_peers`에는 출처(`model_from`, `effort_from`)도 넣어요. 한도 판정과 프로필도 실제 값을 써요. CLI 인자는 바꾸지 않아요. |
| 6. API | 새 경로는 만들지 않아요. `/api/health`의 CLI 항목과 노드 항목에 `defaults`를 더해요. 백엔드는 잠금 밖에서 파일을 읽어 스냅숏을 두고(health 요청 때와 60초마다), `list_peers`와 한도 판정은 스냅숏만 봐요(2.3). 앱은 설정 파일을 직접 읽지 않아요. 화면은 설정 탭이나 패널을 열 때, 창이 다시 앞에 올 때, 그래프를 바꾸거나 작업 폴더를 바꾸거나 에이전트를 더할 때 다시 물어요(3.7). |

## 2. 백엔드: 기본값 읽기

### 2.1 자료형 (모두 `#[serde(default)]`, 이전 앱은 무시해요)

```rust
pub struct CliDefaults {
    pub model: Option<Found>,   // None: 알 수 없음
    pub effort: Option<Found>,
    pub problems: Vec<String>,  // 읽지 못한 파일과 이유, 화면 툴팁용
}
pub struct Found { pub value: String, #[serde(default)] pub from: Origin }
pub enum Origin {                // serde: {"kind": "...", ...} (snake_case)
    App,                         // 앱 고정값 (Codex 모델)
    Env { name: String },        // 백엔드 프로세스의 환경 변수만
    File { path: String, key: String }, // path는 홈을 `~`로 줄여서. 파일 안 env 블록도 여기예요
    #[default] #[serde(other)] Unknown, // 나중에 더할 출처: 이전 앱은 이것으로 읽어요
}
```

- 출처 enum의 Rust 이름은 `Origin`이에요(`std::convert::From`을 가리지 않으려고). JSON 모양 `{"kind": …}`는 그대로예요.
- **설정 파일 안의 `env` 블록에서 읽은 값의 출처는 `File`이에요.** `key`에 블록 안 경로를 그대로 적어요: 모델은 `File{path, key: "env.ANTHROPIC_MODEL"}`, 강도는 `File{path, key: "env.CLAUDE_CODE_EFFORT_LEVEL"}`. `Env`는 백엔드 프로세스의 환경 변수(`ANTHROPIC_MODEL`, `CLAUDE_CODE_EFFORT_LEVEL`)에서 읽은 값만이에요.
- `Origin`에는 처음부터 `#[serde(other)] Unknown`을 둬요. 출처 종류를 나중에 더해도 이전 앱의 `/api/health` 읽기가 깨지지 않게 하려는 거예요(`LoginState`와 같은 방식). `Unknown` 출처의 값은 그대로 보여 주고, 툴팁에는 `{머신}의 CLI 설정에서 읽었어요`라고 써요.
- `RuntimeHealth.defaults: Option<CliDefaults>`: 그 CLI의 머신 단위 값이에요(작업 폴더 설정은 빼요). 카드에서 써요.
- `WorkdirHealth.defaults: Option<CliDefaults>`: 그 노드의 런타임과 작업 폴더 기준 값이에요. 에이전트 칸, 노드 카드, 에이전트 설정의 프로필 한 줄에서 써요.
- `WorkdirHealth.runtime: Option<Runtime>`(`#[serde(default)]`): `defaults`를 읽은 런타임이에요. 앱은 이 값이 노드의 지금 런타임과 같을 때만 `defaults`를 써요(3.5). 런타임을 바꾼 직후, 바꾼 내용이 백엔드에 닿기 전에 온 health가 이전 CLI의 값을 보이지 않게 하려는 거예요. 이 필드가 없는 이전 백엔드면 응답의 런타임이 노드와 같다고 보고 예전처럼 판단해요.
  - 작업 폴더는 `graph.workdir_for(node)`의 `Option<PathBuf>`로 정해요. `None`이면 작업 폴더 단계만 건너뛰고, 스냅숏 키 `(런타임, None)`의 **머신 단위 값**을 그대로 써요. 화면용 `path` 문자열(`"(선택 안 함)"`)은 경로로 쓰지 않아요.
  - `Hub::health`는 메모리에 올라온 그래프의 노드만 담아요(daemon.rs:243). 그래서 화면은 지금 보는 그래프가 올라온 뒤에 다시 물어요(3.7).
- 이 값은 **CLI 단계만** 담아요. 에이전트 설정과 프로젝트 기본값은 화면과 `list_peers`가 이 위에 얹어요(3.1).

### 2.2 읽는 순서

먼저 오는 것이 이겨요. 각 파일에서는 아래에 적은 키만 읽어요. 설정 파일에는 API 키 같은 다른 값도 들어 있으니, 다른 키는 응답에도 로그에도 남기지 않아요.

**Claude** [추정: Claude Code 문서의 우선순위를 따랐고, 이 PC의 CLI 버전으로 확인하지는 않았어요]

모델:
1. 환경 변수 `ANTHROPIC_MODEL`
2. 관리자 설정 파일의 `env.ANTHROPIC_MODEL`, 그다음 `model`. 위치는 Linux `/etc/claude-code/managed-settings.json`, macOS `/Library/Application Support/ClaudeCode/managed-settings.json`, Windows `C:\Program Files\ClaudeCode\managed-settings.json`이에요.
3. `<작업 폴더>/.claude/settings.local.json`의 `env.ANTHROPIC_MODEL`, 그다음 `model` (노드 기준일 때만)
4. `<작업 폴더>/.claude/settings.json`의 같은 두 키 (노드 기준일 때만)
5. `$CLAUDE_CONFIG_DIR/settings.json`, 없으면 `~/.claude/settings.json`의 같은 두 키

강도: 같은 순서로 봐요. 맨 먼저 환경 변수 `CLAUDE_CODE_EFFORT_LEVEL` [추정]을 보고, 그다음 각 파일에서 `env.CLAUDE_CODE_EFFORT_LEVEL`, 그다음 `effortLevel`을 봐요. 값이 `effort_options(ClaudeCli)`에 없으면 **그 단계에서 멈춰요**. 강도는 `None`이고 `problems`에 `{경로}: "effortLevel" 값을 앱이 몰라요`를 넣어요(환경 변수면 `환경 변수 CLAUDE_CODE_EFFORT_LEVEL 값을 앱이 몰라요`). 아래 순위로 넘어가지 않는 이유는 CLI가 그 위 값을 쓰거나 거부하기 때문이에요. 넘어가면 화면이 실제와 다른 값을 보이게 돼요. 이때 모르는 값 자체는 `problems`에 넣지 않아요.

**Codex**
- 모델: 언제나 `Found{ value: Runtime::CodexCli.default_model(), from: App }`이에요(4장).
- 강도: `CODEX_HOME`, 없으면 `~/.codex`의 `config.toml`을 봐요. 맨 위에 `profile = "x"`가 있으면 `[profiles.x].model_reasoning_effort`를 먼저 보고, 없으면 맨 위의 `model_reasoning_effort`를 봐요. 출처의 `key`는 profile 값이면 `profiles.{x}.model_reasoning_effort`, 맨 위 값이면 `model_reasoning_effort`예요. 값이 `effort_options(CodexCli)`에 없으면 Claude와 같이 그 단계에서 멈추고 `None`과 `{경로}: "model_reasoning_effort" 값을 앱이 몰라요`를 넣어요. profile 안의 값이 모르는 값이면 맨 위 값으로 넘어가지 않아요. 작업 폴더의 Codex 설정은 읽지 않아요 [추정: 지원 여부를 확인하지 못했어요].

**Antigravity**
- 모델과 강도 모두 `None`이에요. 기본값을 알려 주는 명령이 없기 때문이에요(`agy models`는 목록만 줘요). 나중에 알 방법이 생기면 이 표에 출처를 더해요.

### 2.3 언제 읽나: 스냅숏

설정 파일 읽기(파일 확인 포함)는 **어떤 잠금도 쥐지 않은 채로만** 해요. 다른 곳은 읽어 둔 스냅숏만 봐요.

- 백엔드에 `RuntimeDefaults`를 하나 둬요. `RuntimeBlocks`처럼 `Hub`가 만들어 모든 그래프의 `AgentRuntime`에 `Arc`로 나눠 줘요.
  - 안에는 `Mutex<HashMap<(Runtime, Option<PathBuf>), CliDefaults>>` 스냅숏이 있어요. 키의 경로는 작업 폴더이고, `None`은 머신 단위 값이에요.
  - 이 잠금은 맨 끝 잠금이에요. 쥔 채로 다른 잠금을 잡거나 파일을 읽지 않아요. 잠금 순서는 그래프 `State` → `RuntimeBlocks` → `RuntimeDefaults`예요.
- 새로 읽는 때(모두 잠금 밖):
  1. `GET /api/health`를 처리할 때. 먼저 각 그래프의 `State`를 잠깐 쥐고 (런타임, 작업 폴더) 목록을 모은 뒤 놓아요. 그다음 파일을 읽어 스냅숏을 바꾸고, 그 스냅숏으로 응답을 만들어요. 화면이 사건 뒤에 다시 물으면 새 값을 받는 이유예요.
  2. 백엔드가 시작할 때와, 그 뒤 60초마다 [추정] 백그라운드 스레드에서. 화면을 열어 두지 않아도 `list_peers`와 한도 판정이 너무 낡지 않게 하려는 거예요.
  - 파일마다 (경로, 수정 시각, 크기)를 기억해서, 바뀌지 않았으면 다시 파싱하지 않아요.
- 스냅숏만 보는 곳: `list_peers`, 시스템 프롬프트의 프로필(`node_profile`), `model_family`.
  - `model_family`와 `node_profile`은 `cli: Option<&CliDefaults>`를 받아요. 백엔드 호출처는 `RuntimeDefaults::for_node(graph, node)`로 스냅숏에서 꺼낸 값을, 화면은 health의 그 노드 값이나 `None`을 넘겨요.
  - 스냅숏에 그 (런타임, 작업 폴더)가 없으면(방금 더한 노드, 바꾼 작업 폴더) 모르는 것으로 봐요. Codex도 마찬가지라 그때 `list_peers`의 모델은 `""`, `model_from`은 `"unknown"`이에요. 다음에 새로 읽을 때 채워져요.
  - 한도 판정(`model_family`)은 모델을 모르면(`""`) 그 런타임의 앱 기본 모델(`Runtime::default_model()`, Codex는 `gpt-6.1-sol`)로 판정해요. 스냅숏이 없어도 CLI에 실제로 넘기는 값과 같게 판정하려는 거예요.
- 시험: `RuntimeDefaults`는 값을 직접 넣을 수 있게 만들어요(`RuntimeDefaults::with(...)`). 읽는 함수는 홈 폴더, 환경 변수, 관리자 설정 경로를 인자로 받아요.
  - `cfg!(test)`에서는 백그라운드 읽기를 하지 않고, 스냅숏이 비어 있어요. 그래서 개발자 PC의 `~/.claude/settings.json`이나 `ANTHROPIC_MODEL`이 기존 시험(`block_tests` 등)에 섞이지 않아요.
- 깨진 파일:
  - JSON이나 TOML이 깨져 있으면, 그 단계에서 **아직 찾지 못한** 모델과 강도는 `None`이에요. 더 아래 순위의 파일로 넘어가지 않아요. 깨진 파일을 CLI가 어떻게 다루는지 모르기 때문이에요. 위 순위(환경 변수나 앞 파일)에서 이미 정해진 값은 그대로예요. Codex는 모델이 늘 `App`이라 깨진 `config.toml`이어도 모델은 남고 강도만 `None`이에요.
  - **`problems`에는 위치만 넣어요**: `{경로}: 형식이 잘못됐어요 ({줄}:{칸})`. 위치를 모르면 `{경로}: 형식이 잘못됐어요`예요.
  - 파서 오류 글의 원문은 응답에도 로그에도 넣지 않아요. TOML·JSON 파서의 오류 글에는 문제 줄의 원문(토큰이나 env 값)이 들어갈 수 있고, 그 글이 `/api/health`를 타고 원격 앱까지 가기 때문이에요.
  - 읽기 오류(권한 등)는 `{경로}: 읽을 수 없어요 ({io::ErrorKind})`로 써요.
- 파일이 없는 것은 문제가 아니에요. 조용히 다음 순위로 넘어가요.
- 구현 메모: `toml` 크레이트는 더하지 않았어요. 이미 있던 `toml_edit`(`parse` 기능만)을 dependencies로 옮겨 `config.toml`을 읽어요.

## 3. 화면

### 3.1 실제 값 고르기 (순수 함수 하나)

`fn shown_default(scope, runtime, node_value, graph_value, cli: Option<&CliDefaults>, field) -> Shown`

- 에이전트 칸(`scope = Agent`)에서는 프로젝트 기본값이 있으면 그 값이고, 출처는 `프로젝트 기본 모델`(강도는 `프로젝트 기본 강도`)이에요. 없으면 `cli`의 값이에요.
- 카드(`scope = Project`)에서는 `cli`의 값만 봐요.
- 모델은 그 런타임의 목록 이름으로 바꿔서 보여 줘요(`opus` → `Opus`). Codex의 앱 기본값과 Antigravity도 같아요(`앱 기본값 · {목록 이름}`, `Gemini 4 Neon (High)`). 목록에 없거나 목록을 아직 못 받았으면 id 그대로 보여 줘요. Claude 별칭이 실제로 어느 버전인지는 CLI가 정해요. 그 머신에서 마지막으로 돈 버전을 알면 `Opus 5.6`처럼 붙이고, 모르면 `Opus`예요([모델 버전 규약](model-version-spec.md) 3절).

### 3.2 문구 (닫힌 드롭다운에 보이는 글)

| 곳 | 런타임 | 값을 앎 | 알 수 없음 |
|---|---|---|---|
| 카드 · 모델 | Claude | `CLI 설정 · Opus` | `CLI가 정함` |
| 카드 · 모델 | Codex | `앱 기본값 · {gpt-6.1-sol의 목록 이름}` (목록에 없으면 `앱 기본값 · gpt-6.1-sol`) | (항상 앎) |
| 카드 · 모델 | Antigravity | — | `CLI가 정함` |
| 카드 · 강도 | Claude, Codex | `기본 · xhigh` | `기본 강도` (지금 글) |
| 카드 · 강도 | Antigravity | 3.4에서 고를 수 있으면 지금처럼 | `모델에 따름` (비활성, 3.4) |
| 에이전트 · 모델 | 모두 | `기본값 · Opus` | `기본값 · CLI가 정함` |
| 에이전트 · 강도 | Claude, Codex | `기본 · xhigh` | `기본 강도` (지금 글) |
| 에이전트 · 강도 | Antigravity | 3.4에서 고를 수 있으면 지금처럼. 실제 모델(에이전트 값, 없으면 프로젝트 기본 모델) id 끝에 강도가 있으면 `기본 · {접미사}` | `모델에 따름` (비활성, 3.4) |

- Claude 모델은 그 머신에서 돈 버전을 알면 버전까지 보여 줘요: `CLI 설정 · Opus 5.6`, `기본값 · Opus 5.6`. 설정에 모델이 없어도 계정 기본값으로 돈 것을 알면 `CLI가 정함 · Opus 5.6`(에이전트 칸은 `기본값 · Opus 5.6`)이에요([모델 버전 규약](model-version-spec.md) 4.1).
- 강도를 모를 때 `CLI가 정함`을 쓰지 않는 이유가 있어요. 에이전트 강도 칸(130 px)에서 `▾`와 여백을 빼면 `기본 · CLI가 정함`은 잘릴 가능성이 커요 [추정]. 그래서 지금 글을 두고, 출처는 툴팁(3.3)으로 알려 줘요.
- 드롭다운을 열었을 때 맨 위 항목(빈 값)도 같은 글이에요. 지금처럼 `model_effort_dropdowns`가 빈 값 항목의 글을 덮어써요. 목록 함수의 `기본값 (gpt-6.1-sol)`(model.rs:139)은 화면에 보이지 않으니 고치지 않아도 돼요.
- 카드 위 안내문: `에이전트 설정에서 모델을 '기본값'으로 두면 여기서 고른 모델을 써요. 여기도 비워 두면 각 CLI 설정을 따르고, Codex 모델만 앱 기본값을 써요.`

### 3.3 출처 툴팁

닫힌 칸에 마우스를 올리면 한 줄로 보여 줘요. `{머신}`은 로컬이면 `이 PC`, 원격이면 머신 이름이에요. 색은 지금 툴팁(`TextTooltip`, `TEXT`)을 그대로 써요.

| 경우 | 툴팁 |
|---|---|
| 프로젝트 기본값 (에이전트 칸) | 모델 `개요 설정의 기본 모델에서 정했어요` / 강도 `개요 설정의 기본 강도에서 정했어요` |
| `File` | `{머신}의 {path}에 있는 "{key}" 값이에요` |
| `Env` | `{머신}에서 백엔드의 환경 변수 {name} 값이에요` (백엔드 프로세스의 환경 변수만. 설정 파일의 `env` 블록은 `File` 줄이에요, 2.1) |
| `App` | `모델을 비워 두면 앱이 이 모델을 넘겨요. Codex 설정의 model은 쓰지 않아요` |
| `Unknown` | `{머신}의 CLI 설정에서 읽었어요` |
| Antigravity 모델 id에서 온 강도(`기본 · {접미사}`) | `모델 이름 {id}에 들어 있는 강도예요`. 프로젝트 기본 모델에서 왔으면 `개요 설정의 기본 모델 {id}에 들어 있는 강도예요` |
| 에이전트가 직접 고른 값, 고를 수 있는 Antigravity 강도를 모를 때 | 툴팁 없음 (지금과 같아요. 직접 고른 값은 출처가 분명해서요). 다만 Claude 모델의 별칭과 고정은 [모델 버전 규약](model-version-spec.md) 4.1의 글이에요 |
| 모델을 모름, `problems` 없음 | Claude `{머신}의 Claude 설정에 모델이 없어서 계정 기본값을 써요` / Antigravity `Antigravity는 기본 모델을 알려 주지 않아요` |
| 강도를 모름, `problems` 없음 | `{머신}의 {CLI} 설정에 강도가 없어서 모델 기본값을 써요` ({CLI}는 `Claude` 또는 `Codex`) |
| 모름, `problems` 있음 | `{머신}의 {그 칸의 첫 문제}` (예: `이 PC의 ~/.claude/settings.json: 형식이 잘못됐어요 (3:5)`). 모델 칸은 `값을 앱이 몰라요`로 끝나는 줄을 건너뛰어요. 그 줄은 강도에만 생겨요(모델 값은 앱이 검사하지 않음). 건너뛰고 남는 줄이 없으면 `problems` 없음 줄을 써요 |
| Antigravity 강도 비활성 | `Antigravity는 모델 이름으로 강도를 정해요. 강도가 나뉜 모델을 고르면 강도도 고를 수 있어요` |
| 이전 백엔드, 아직 모름 | 툴팁 없음 (지금과 같아요) |

- Claude 모델의 기본값이 돈 버전을 알면 닫힌 칸 툴팁의 출처 다음 줄에 `3시간 전에 Opus 5.6으로 돌았어요`를 더해요. 목록의 둘째 줄은 출처만이에요([모델 버전 규약](model-version-spec.md) 4.1).
- 글이 칸보다 길어 잘리면 툴팁 맨 앞 줄에 전체 글을 넣고, 출처는 둘째 줄에 넣어요.
- 이 표는 순수 함수 하나로 만들어요(예: `source_text(machine: Option<&str>, runtime, field, shown) -> Option<String>`). 닫힌 칸 툴팁, 열린 목록의 둘째 줄, 비활성 이유가 모두 이 함수에서 와요.
- **포커스**: 드롭다운 버튼은 포커스를 받아요. 클릭으로 포커스를 준 뒤 Enter·Space로 열고 닫아요. 목록이나 이유 팝업을 닫거나 항목을 고르면, **연 방법과 상관없이** 포커스를 열기 전 자리(보통 캔버스)로 돌려줘요. 그래야 드롭다운을 쓴 뒤에도 캔버스 단축키(Delete, Ctrl+Z 등)가 바로 먹어요. 앞 자리가 없어졌으면 캔버스로 돌려줘요. 지금 앱에는 Tab으로 칸을 옮기는 기능이 없고, 포커스는 클릭으로만 들어가요. Tab 이동이 생기면 그때 드롭다운의 차례도 같이 정해요.
- 키보드 사용자도 출처를 볼 수 있어야 해요. 그래서 드롭다운을 열면 맨 위 항목 아래에 같은 출처 글을 흐린(`FAINT`) 두 번째 줄로 보여 줘요.
- 이렇게 하려면 `dropdown`(sidebar.rs:2433)을 넓혀야 해요. 이 함수는 앱이 직접 만든 것이라 고칠 수 있어요.
  - 항목은 `(value, label)` 대신 `DropOption { value, label, sub: Option<String> }`로 받아요.
  - 팝업 폭은 최대 320 px이고 [추정], `sub`는 줄을 바꿔 써요.
  - 닫힌 버튼에 `tooltip: Option<String>`을 붙여요.
  - `disabled_reason: Option<String>`을 더해요. 값이 있으면 글을 `FAINT`로 그리고 `▾`도 흐리게 그려요.
    - 클릭하거나 포커스 상태에서 Enter·Space를 누르면 목록 대신 이유 한 줄만 있는 팝업이 열려요. 그 줄은 고를 수 없고, Esc나 바깥 클릭으로 닫혀요.
    - 마우스를 올리면 같은 이유가 툴팁으로도 떠요.
    - 이렇게 해서 키보드 사용자도 비활성 이유를 볼 수 있어요. 칸 아래에 안내 글을 따로 두지는 않아요(gui-plan 원칙 1).

### 3.4 Antigravity 강도 비활성

- 실제 모델은 에이전트 칸이면 에이전트 값, 없으면 프로젝트 기본 모델이에요. 카드는 프로젝트 기본 모델이에요. 지금 `model_effort_dropdowns`는 에이전트 값만 받으니(sidebar.rs:1453), 실제 모델을 따로 넘겨요.
- 다음 경우에 강도 칸을 비활성으로 두고 `모델에 따름`을 보여 줘요.
  - 실제 모델이 비어 있을 때(모델 목록을 불러오는 중이어도요. 빈 모델에는 강도가 없어요)
  - 모델 목록을 받았는데 그 모델에 강도 변형이 없을 때(`agy_current`의 접미사가 `None`이고, 같은 계열에 강도가 하나도 없을 때)
- 실제 모델이 있고 모델 목록을 불러오는 중이면 지금처럼 둬요(`loading_efforts`). 아직 모르는 걸 막지 않으려는 거예요.
- 에이전트 모델이 비어 있고 프로젝트 기본 모델에 강도 변형이 있으면, 강도 목록은 전체 `effort_options(Agy)`가 아니라 그 계열의 강도만 보여 줘요(sidebar.rs:2576 고치기).
- 에이전트 모델이 비어 있고 프로젝트 기본 모델 id 끝에 강도가 있으면(예: `…-high`), 강도 칸의 빈 값 글은 `기본 강도`가 아니라 `기본 · high`예요. 실제로 그 강도로 돌기 때문이에요(qa 권고 c). 툴팁은 3.3의 프로젝트 기본 모델 줄이에요. 지금은 에이전트 모델에 접미사가 있을 때만 `기본 · {접미사}`예요(sidebar.rs:2573).
- 저장된 강도 값은 지우지 않아요. 강도가 나뉜 모델을 고르면 그 값이 다시 살아나요.

### 3.5 캔버스 노드 카드

- 지금 `Claude · {model}`을 만드는 곳(canvas.rs:1341)에 3.1의 값을 넣어요. 값을 알면 `Claude · Opus`(버전을 알면 `Claude · Opus 5.6`, [모델 버전 규약](model-version-spec.md)), 모르면 지금처럼 `Antigravity`만 보여 줘요.
- 이름 형식은 하나로 맞춰요. 직접 고른 모델도 목록 이름으로 보여 줘요(`Claude · opus` → `Claude · Opus`). 목록에 없거나 목록을 아직 못 받았으면 id를 그대로 보여 줘요.
- 기본값에서 온 값과 직접 고른 값을 카드에서 구분하지 않아요(gui-plan 원칙 1: 이상하지 않은 정보는 늘리지 않아요). 카드 둘째 줄과 툴팁이 같은 문자열을 쓰는데, `(기본값)`은 툴팁 문자열에만 붙여요.
- 노드 카드의 값은 `WorkdirHealth.defaults`(그 노드 것)에서 와요. 그 노드가 health에 아직 없으면(방금 더한 에이전트, 런타임을 바꾼 노드) **대기로 봐요**(3.6): 카드는 지금처럼, 에이전트 칸은 지금 문구(`기본값`, `기본 강도`)예요. `CLI가 정함`을 쓰지 않는 이유는 Codex 노드에서 틀린 말이 되기 때문이에요. 다시 물은 뒤 채워요.
- 런타임을 바꾼 노드는 그 노드의 이전 `defaults`(다른 CLI의 값)를 쓰지 않아요. 새 응답의 런타임이 노드와 같을 때만 써요.

### 3.6 대기, 오류, 이전 백엔드, 좁은 폭

- 대기: 첫 health 응답 전, 응답에 `defaults`가 없을 때(이전 백엔드), 그 노드가 응답에 아직 없을 때(3.5)는 **지금 문구를 그대로** 써요(카드 `CLI 기본값`과 `기본 강도`, 에이전트 칸 `기본값`과 `기본 강도`). 이전 백엔드가 Codex에 넘기는 값이 다를 수 있어서, 앱 쪽에서 추측해 채우지 않아요.
- 오류: health를 가져오지 못하면 **같은 백엔드(`backend_key`)에서** 마지막으로 받은 값을 계속 써요. 받은 적이 없으면 지금 문구를 써요. 따로 오류 표시를 하지는 않아요. health 카드가 이미 연결 문제를 보여 줘요.
- 머신 바꾸기와 다시 연결: `reset_health` 때 `defaults`도 함께 비워요. 새 응답이 올 때까지 지금 문구로 돌아가요. 앞 머신의 값이 다른 머신의 칸에 보이면 안 되기 때문이에요.
- CLI를 설치하지 않은 런타임: 읽은 값이 있으면 그대로 보여 줘요. 설정 파일은 CLI가 없어도 있을 수 있고, 설치 상태는 health 카드와 런타임 버튼의 `⚠`가 이미 보여 줘요. 한 곳에 한 정보를 두는 원칙이에요.
- 좁은 폭: 카드 강도 칸(118 px)과 에이전트 강도 칸(130 px)에 `기본 · xhigh`는 들어가요 [추정]. 넘치면 `…`로 자르고 툴팁 맨 앞 줄에 전체 글을 넣어요(3.3).
- 키보드: 클릭으로 포커스를 준 뒤 Enter·Space로 여닫아요(Tab 이동은 생기면 그때 정해요). 출처는 드롭다운을 열었을 때 두 번째 줄로 볼 수 있어요(3.3). 비활성 칸은 열면 이유 한 줄이 보여요(3.3).

### 3.7 다시 묻는 때

- 지금의 health 흐름(health_ui.rs `health_poll_due`, `refresh_health`, `recheck_health`, `HEALTH_BACKOFF`)은 그대로 둬요. 이 규약은 **사건이 있을 때 다시 묻기**만 더해요.
- 다음 사건이 있으면 `GET /api/health`를 다시 불러요.
  - 개요 설정 탭을 열 때
  - 에이전트 설정 패널을 열 때. 설정 탭에서 다른 에이전트를 고르는 것도 여기에 들어가요(10초 제한은 걸려요)
  - 앱 창이 다시 앞에 올 때. 지금은 `window_active`를 덮어쓰기만 하니(mod.rs:2244), `false → true`로 바뀌는 순간을 새로 잡아야 해요. 사용자가 편집기에서 설정을 고치고 돌아오는 경우를 위해서예요.
  - 같은 머신에서 다른 그래프를 열 때(`commit_view`). 새로 연 그래프는 직전 health에 없을 수 있어요.
  - 작업 폴더를 바꾸거나(프로젝트 또는 에이전트), 에이전트를 더하거나, 에이전트의 런타임을 바꿨을 때. `sync()`로 백엔드에 보낸 뒤에 물어요. 그 응답에도 아직 반영되지 않았으면 다음 사건 때 채워져요. 이 경우는 허용해요.
- 다시 물을 수 있는 조건이 세 가지 있고, 셋 다 맞아야 물어요.
  - `!health_loading`일 때만 물어요. 진행 중인 `recheck_health`나 CLI 설치 응답을 버리지 않게 하려는 거예요.
  - 실패 대기 중(`health_retry_at`이 아직 오지 않음)이면 묻지 않아요.
  - 같은 백엔드(`backend_key`)에는 10초에 한 번까지만 물어요 [추정]. 이 시계는 `reset_health`(머신 바꾸기, 다시 연결) 때 0으로 돌려요.
- 10초 제한은 이 사건 묻기에만 걸어요. `health_poll_due`의 2초 폴링(`checking`, 진행 중인 작업)과 `↻ 다시 점검` 버튼에는 걸지 않아요.
- **걸린 사건은 버리지 않아요.** 10초 제한, `health_loading`, 실패 대기에 걸린 사건은 "물을 것 있음" 표시 하나로 남겨 둬요(여러 번 걸려도 하나). 제한이 풀리면(10초가 지나거나, 진행 중인 응답이 끝나거나, 실패 대기가 끝나면) 한 번 물어요. 예를 들어 설정을 연 직후 10초 안에 런타임을 바꿔도 10초 뒤에는 새 값이 보여요. `reset_health`(머신 바꾸기, 다시 연결) 때 이 표시는 지워요. 어차피 새로 묻기 때문이에요.
- 주기적으로 묻는 것은 더하지 않아요.

## 4. Codex: 이름을 바로잡고 동작은 두기 (추천)

추천: **비우면 앱이 `gpt-6.1-sol`을 넘기는 동작은 그대로 두고, 이름만 `앱 기본값`으로 바꿔요.**

이유:
- 동작을 바꾸면, 기본값으로 둔 기존 Codex 에이전트가 말없이 다른 모델로 바뀌어요. 이 PC라면 `~/.codex/config.toml`의 `gpt-5.6-terra`로 바뀌는데, 지금 쓰는 모델보다 이전 세대예요. 사용자가 알아채기 어렵고 결과 품질이 바뀌어요.
- 앱 값은 늘 알 수 있어서 화면이 "알 수 없음"을 보여 줄 일이 없어요.
- CLI 설정 모델을 쓰고 싶은 사람은 카드에서 그 모델을 고르면 돼요. 한 번만 고르면 되는 일이에요.

다른 길(비우면 CLI 설정을 따르기)의 장점은 Claude와 말이 같아진다는 것뿐이에요. 하지만 기존 사용자의 모델이 바뀌고, config.toml에 `model`이 없을 때 Codex가 무엇을 쓰는지 다시 알 수 없게 돼요. 그래서 고르지 않았어요.

함께 정하는 것: 앱 고정값(`gpt-6.1-sol`)이 오래되면 코드에서 바꿔요. 그때 화면 글은 `default_model()`에서 오니까 따로 고칠 곳이 없어요.

## 5. `list_peers`, 프로필, 한도

- `list_peers`의 각 동료:
  - `model`, `effort`: 3.1의 값(에이전트 기준)이고, 모르면 `""`예요.
  - `model_from`, `effort_from`: `"agent" | "graph" | "cli" | "app" | "unknown"` 중 하나예요(새 필드).
  - `list_peers` 도구 설명(`src/mcp.rs`)에 한 줄을 더해요: `When model_from or effort_from is "cli" or "app", the value is the default in use, not that agent's setting: a new agent doesn't need it written in.` 실제 값을 본 에이전트가 자식을 만들 때 모델을 굳혀 넣는 일을 줄이려는 거예요.
  - `create_graph`의 응답(tools.rs:272)은 바꾸지 않아요. 만든 그래프의 설정을 그대로 돌려주는 곳이라, 거기에 실제 값을 넣으면 에이전트가 그 값을 설정으로 다시 써넣을 수 있어요. 앞으로 만들 그래프 편집 MCP의 `get_graph`도 같아요. 저장된 값(`""`)을 그대로 돌려줘요(`docs/graph-edit-mcp-spec.md`와 같아요).
- `capabilities::node_profile`도 이 값으로 프로필을 만들어요. 그래서 기본값인 Claude 에이전트도 Opus 프로필을 받아요.
  - 함수 안에서 설정 파일을 읽지 않아요. 대신 `node_profile(graph, node, cli: Option<&CliDefaults>)`로 읽은 값을 받아요.
  - 백엔드(`list_peers` tools.rs:79, 시스템 프롬프트 state.rs:272·298)는 2.3의 스냅숏 값을 넘겨요.
  - 앱의 에이전트 설정 프로필 한 줄(sidebar.rs:1476)은 `self.health`의 그 노드 `WorkdirHealth.defaults`를 넘겨요. 앱이 이 PC의 파일을 읽으면 원격 머신의 에이전트를 잘못 보여 주고, 매 프레임 UI 스레드에서 디스크를 읽게 되기 때문이에요. 값이 없으면 `None`을 넘기고, 그러면 지금과 같아요.
- `blocks::model_family(graph, node, cli: Option<&CliDefaults>)`도 이 값을 써요(2.3의 스냅숏에서, 인자로 받아요). Claude 모델이 비어 있고 CLI 설정이 `opus`면 Opus 계열로 판정해요. 호출처(scheduler.rs의 `block_gate` 등, limit_notice.rs, outside.rs, runtime/mod.rs)는 상태 잠금을 쥔 채 부르니, 스냅숏 말고는 아무것도 읽지 않아요. `docs/quota-routing-spec.md` 1.1 표와 시험 2의 해당 문장을 같이 고쳤어요.
  - 판정은 지금처럼 소문자 `contains("opus")`·`contains("sonnet")`이에요. 그래서 `opusplan`, `claude-opus-…`도 Opus예요. `default`처럼 계열이 안 보이는 값은 계열을 모르는 것(계정 전체 막힘만 걸림)이 맞아요.
  - **사용자에게 새로 보이는 변화**: 업그레이드 직후 저장돼 있던 Opus 주간 막힘(`runtime-blocks.json`)이, CLI 설정이 opus인 기본값 Claude 에이전트도 곧바로 붙잡아요. `list_peers`의 `limit`도 그 에이전트들에게 붙기 시작해요. 실제로 그 에이전트들이 Opus를 쓰니까 의도한 동작이에요. 릴리스 노트에 한 줄 적어 주세요(release 담당).
- **CLI 명령을 만드는 곳(scheduler.rs:1575, cli.rs의 build_*_command)은 지금처럼 `model_for`, `effort_for`를 써요.** 읽은 기본값을 인자로 넘기지 않아요. 넘기면 CLI가 스스로 정하던 것을 앱이 덮어쓰게 되고, 환경 변수와 별칭 해석이 달라질 수 있어요.

## 6. 완료 기준

자동 시험:
1. Claude 읽기 순서: 임시 HOME과 작업 폴더에서 `ANTHROPIC_MODEL` > `settings.local.json` > `settings.json`(작업 폴더) > `~/.claude/settings.json` 순서가 지켜져요. `env.ANTHROPIC_MODEL`이 같은 파일의 `model`보다 먼저이고, 그 출처는 `File{path, key: "env.ANTHROPIC_MODEL"}`이에요(강도의 `env.CLAUDE_CODE_EFFORT_LEVEL`도 같은 모양). 환경 변수에서 읽은 것만 `Env`예요. 관리자 설정 경로는 함수 인자로 바꿀 수 있게 해서 시험해요.
2. `CLAUDE_CONFIG_DIR`가 있으면 그 폴더의 settings.json을 읽어요.
3. 깨진 JSON이면 아직 찾지 못한 값은 `None`과 `problems` 한 줄(`형식이 잘못됐어요 (줄:칸)`)이 나오고, 아래 순위 파일의 값은 쓰지 않아요. 위 순위에서 이미 정해진 값(예: 환경 변수의 모델)은 그대로예요. 파일이 없으면 `problems`가 비어 있어요. 위 순위의 `effortLevel`이 모르는 값(`"turbo"`)이면, 아래 파일에 `medium`이 있어도 `None`과 `"effortLevel" 값을 앱이 몰라요`가 나와요. Codex profile 안의 모르는 값도 같아요.
4. Codex: 모델은 언제나 `App`과 `default_model()`이에요. 강도는 `profile`이 있으면 `[profiles.x]` 값(key `profiles.x.model_reasoning_effort`)이, 없으면 맨 위 값(key `model_reasoning_effort`)이 나와요. `CODEX_HOME`도 지켜요.
5. Antigravity는 `None`, `None`이에요.
6. 읽은 키 말고는 결과에 아무것도 없어요. settings.json에 `env.ANTHROPIC_API_KEY`를 넣어도 직렬화한 health 응답에 그 문자열이 없어요. 비밀값 바로 옆이 깨진 JSON(`{"env":{"ANTHROPIC_API_KEY":"sk-test-SECRET" x}}`)과 TOML(`api_key = "sk-test-SECRET" x`)에서도 응답, `problems`, 로그에 `sk-test-SECRET`이 없어요.
7. `shown_default`가 3.2 표의 모든 칸 글을 돌려줘요.
8. `list_peers`: 기본값인 Claude 동료의 `model`이 `opus`, `model_from`이 `"cli"`예요. 에이전트가 직접 고른 값이면 `"agent"`예요.
9. 회귀: CLI 설정이 opus여도 모델이 빈 Claude 노드의 명령에 `--model`이 없어요. Codex 노드의 명령에는 여전히 `-m gpt-6.1-sol`이 있어요.
10. `model_family`: 모델이 비어 있고 CLI 설정이 opus인 Claude 노드는 Opus 계열이에요.
11. `defaults`가 없는 이전 health JSON도 읽혀요. 그러면 문구는 지금 그대로예요.
12. 캐시: 파일의 수정 시각이 바뀌면 다시 읽어요.
13. 모르는 `kind`(예: `{"kind":"agy_config"}`)가 든 health JSON도 읽히고, 그 출처는 `Unknown`이 돼요.
14. `node_profile`에 `None`을 넘기면 지금과 같은 프로필이 나오고, Claude `opus` 기본값을 넘기면 Opus 프로필이 나와요. `cfg!(test)`에서는 스냅숏이 비어 있고 기본 경로를 읽지 않아요(2.3).
15. 다시 묻기 판정 함수(예: `defaults_recheck_due(loading, retry_at, last_ask, now)`)가 `health_loading` 중, 실패 대기 중, 10초 안에는 `false`를 돌려줘요. `reset_health` 뒤에는 바로 `true`예요.
15a. 걸린 사건: 10초 안에 사건이 세 번 와도 묻지 않고 표시 하나만 남고, 10초가 지나면 한 번만 물어요. `health_loading` 중에 온 사건은 응답이 끝난 뒤 한 번 물어요. `reset_health` 뒤에는 표시가 없어요.
15b. Antigravity: 에이전트 모델이 비고 프로젝트 기본 모델이 `…-high`면 강도 칸 글이 `기본 · high`이고, 툴팁이 프로젝트 기본 모델 줄이에요.
15c. `WorkdirHealth.runtime`이 노드의 런타임과 다르면 `defaults`를 쓰지 않고 대기 글이에요. 필드가 없으면 예전 판단이에요.
16. Antigravity 강도 비활성 판정: 실제 모델이 비었을 때(목록을 불러오는 중이어도), 그리고 목록이 있는데 강도 변형이 없는 모델일 때 비활성이에요. 모델이 있고 목록을 불러오는 중이면 활성이에요. 에이전트 모델이 비고 프로젝트 기본 모델에 강도 변형이 있으면 그 계열의 강도만 나와요.
17. 캔버스 카드의 모델 글은 직접 고른 값이든 기본값이든 목록 이름이에요(`opus` → `Opus`). `(기본값)`은 툴팁에만 붙어요.
18. 잠금: `model_family`, `list_peers`, `node_profile`은 스냅숏만 봐요. 읽기 함수에 "호출되면 실패" 가짜를 넣은 채 틱과 `list_peers`를 돌려도 통과해요. 스냅숏에 없는 (런타임, 작업 폴더)는 모르는 것이에요.
19. `GET /api/health`는 스냅숏을 새로 읽은 뒤 응답해요. 임시 HOME의 `effortLevel`을 바꾸면 다음 응답의 `defaults.effort.value`가 바뀌어요.
20. 머신 바꾸기: `reset_health` 뒤에는 `defaults`가 비고 문구가 지금 글로 돌아가요. 다른 `backend_key`에서 받은 값은 쓰지 않아요.
21. `source_text`(3.3)가 표의 모든 줄을 돌려줘요. 로컬(`이 PC`)과 원격(머신 이름) 머리말, File·Env·App·Unknown, 모름(모델·강도), problems, Antigravity 비활성 이유를 포함해요.
22. 드롭다운 `disabled_reason`: 열면 이유 한 줄만 있고 고를 항목이 없어요. 포커스 상태의 Enter와 Space도 같아요. 목록이나 팝업을 닫거나 고르면 포커스가 열기 전 자리로 돌아가요.
22a. 대기: health에 아직 없는 노드와 런타임을 바꾼 노드는 지금 문구예요(`CLI가 정함` 아님). 이전 런타임의 값을 쓰지 않아요.
22b. `source_text`의 모델 칸은 `값을 앱이 몰라요` 줄을 건너뛰어요. Antigravity 접미사 강도에는 접미사 툴팁이 있어요.
23. 다시 묻기 빈도: 백엔드가 꺼진 상태에서 사건(탭 열기, 창 포커스)을 1초마다 60번 일으켜도, 판정 함수가 허락하는 요청은 3번 이하예요(실패 뒤 30초 대기).

qa 확인 (임시 HOME과 `AI_GRAPH_STORE`로 띄운 백엔드의 `/api/health` JSON):
24. 이 PC와 같은 설정을 임시 HOME에 두면 Claude `defaults`가 model `opus`(File, `~/.claude/settings.json`, `model`)와 effort `xhigh`로 나와요. Codex는 model `gpt-6.1-sol`(App)과 config.toml의 effort, Antigravity는 둘 다 `null`이에요.
25. 작업 폴더에 `.claude/settings.json {"model":"sonnet"}`을 둔 노드의 `WorkdirHealth.defaults.model`은 `sonnet`이고 `from.path`가 그 파일이에요. 그 노드의 작업 폴더를 바꾼 뒤 다시 물으면 새 폴더 기준 값이 나와요.
26. 깨진 settings.json(비밀값 포함)에서 응답 전체에 비밀값이 없어요. `daemon.log`에도 없어요.
27. `list_peers`(MCP)에 기본값인 Claude 동료의 `model: "opus"`, `model_from: "cli"`가 나와요.

사용자 확인 (화면):
28. 카드에 Claude `CLI 설정 · Opus` / `기본 · xhigh`, Codex `앱 기본값 · {목록 이름}` / `기본 · medium`, Antigravity `CLI가 정함` / `모델에 따름`이 보여요. 각 칸에 마우스를 올리면 3.3의 출처가 떠요.
29. 25번 노드의 에이전트 칸에 `기본값 · Sonnet`이 보이고, 툴팁에 그 파일 경로가 나와요. 캔버스 카드는 `Claude · Sonnet`이에요.
30. 원격 머신을 고르면 툴팁이 그 머신 이름으로 시작해요. 다른 머신으로 바꾼 직후 앞 머신의 값이 보이지 않아요.
31. Antigravity 노드에서 모델이 비어 있으면 강도 칸이 흐려요. 누르면 이유 한 줄이 보이고, Esc로 닫은 직후 캔버스에서 Delete·Ctrl+Z가 바로 먹어요. 모델을 고르면 저장돼 있던 강도가 보여요.
32. 설정 파일을 편집기에서 고치고 앱 창으로 돌아오면(10초 뒤) 글이 바뀌어요.

## 7. 확인하지 못한 것

- Claude의 우선순위, 관리자 설정 경로, `CLAUDE_CODE_EFFORT_LEVEL` 환경 변수는 문서 기준이고 실제 CLI로 확인하지 않았어요 [추정]. 구현 전에 확인할 것:
  - 프로젝트 설정을 작업 폴더에서만 찾는지, git 루트나 상위 폴더에서도 찾는지
  - Windows 관리자 설정 경로(`C:\Program Files\ClaudeCode\`와 `C:\ProgramData\ClaudeCode\` 중 어디인지, 버전마다 다를 수 있어요)
  - 설정 파일의 `env.ANTHROPIC_MODEL`과 실제 환경 변수 중 어느 쪽이 이기는지(이 규약은 환경 변수가 먼저예요)
  - 확인에 `claude -p`를 쓰면 계정 사용량이 들어요. 가능하면 `claude --help`나 문서, 소스로 확인하고, 꼭 실행해야 하면 가장 짧은 프롬프트로 한 번만 해요.
- Codex의 작업 폴더 단위 설정 지원 여부는 확인하지 못했어요.
- 지금 드롭다운은 설명 줄, 비활성, 툴팁을 지원하지 않아요(design-check 확인). 3.3에서 넓히기로 했고, 팝업 최대 폭 320 px은 시험하지 않은 값이에요 [추정].
- 강도 칸 폭에 `기본 · xhigh`가 들어가는지(3.6)는 그려 보지 않았어요 [추정].
- 10초 간격(3.7)과 60초 백그라운드 읽기 간격(2.3)은 시험하지 않은 값이에요 [추정].
- TOML·JSON 파서 오류 글의 정확한 모양은 찍어 보지 않았어요. 그래서 2.3은 파서 글을 아예 쓰지 않는 쪽으로 정했어요.
