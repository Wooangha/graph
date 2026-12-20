# 보안 빈틈 세 가지 막기

상태: 확정 (요청 234, head). design-check가 코드와 대조했고(241), qa-lead가 조건부 통과를 줬어요(242, 반드시 고칠 것 6개 반영, 다시 검토하지 않음). 코드는 고치지 않았어요.
함께 고친 문서: `docs/quota-routing-spec.md` 5.2절 권한 표와 12절(대신 실행이 이 규약의 점검 결과를 따르게).
범위: 읽기 전용 Codex의 저장소 읽기, Codex의 웹 끄기, Antigravity의 웹 가져오기. 각 CLI에 넘기는 인자, 백엔드의 점검, 화면 문구.
하지 않을 일: 토큰 저장 방식 바꾸기, 명령 실행을 켠 에이전트 가두기(그 에이전트는 이미 "이 PC의 다른 그래프도 건드릴 수 있을 만큼 신뢰"하는 것으로 화면이 말해요. sidebar.rs:1549), Claude 쪽 변경.

## 0. 확인한 사실

확인 방법은 세 가지예요. 계정 사용량을 쓰는 실행(모델 호출)은 하지 않았어요. 토큰 파일은 열지 않았고, 시험은 임시 폴더의 가짜 파일로 했어요.
- 코드 읽기
- CLI 도움말 읽기
- 계정을 쓰지 않는 두 명령
  - `codex sandbox`: 이 PC의 샌드박스 안에서 명령만 돌려요.
  - `codex debug prompt-input`: 모델에게 갈 도구 목록과 지시문을 보여 주기만 해요.

판본: codex-cli 0.177.4, agy 1.6.0, Claude Code 2.1.346 (이 PC, 2026-12-19).

### 0.1 읽기 전용 Codex가 저장소를 읽음: **확인함**
- 앱은 명령 실행이 꺼진 Codex에 `-c sandbox_mode="read-only"`만 넘겨요(cli.rs:385, 394).
- `codex sandbox -P :read-only -- cat <임시폴더>/store/fake-token`은 파일 내용을 그대로 출력했어요. 같은 샌드박스에서 쓰기는 `Read-only file system`으로 막혔어요. 읽기 전용은 쓰기만 막고 읽기는 어디든 열어 둬요.
- 저장소(`~/.ai-graph`)에는 다음이 있어요.
  - `daemon-token`: 백엔드 API 전체 권한
  - `turns/`: 노드마다의 MCP 설정(노드 토큰)
  - `logs/`, `graphs/`: 다른 그래프의 기록과 설정
- 같은 샌드박스 안에서는 네트워크 소켓을 만들 수 없었어요(`socket()` 실패, 샌드박스 밖에서는 `ECONNREFUSED`). 그래서 읽기 전용 Codex가 토큰으로 HTTP API를 **직접** 부르지는 못해요.
- 하지만 읽은 토큰을 답장이나 로그에 실어 다른 에이전트나 원격 화면으로 보낼 수는 있어요. 다른 그래프의 내용을 읽는 것도 그 자체로 정보가 새는 일이에요.
- 비교:
  - Claude: 명령 실행이 꺼져 있으면 저장소 안의 Read·Glob·Grep을 막아요(cli.rs:265).
  - Antigravity: 허락을 물어 오면, 실행 권한과 상관없이 저장소 안 read·search 요청을 거부해요(acp.rs:204). 묻지 않는 `auto` 모드(명령 실행과 웹이 모두 켜진 노드)에서는 이 판정이 불리지 않아요(0.3과 같은 구조). 명령 실행이 켜진 노드라 신뢰 범위 안이에요.
  - Codex만 빠져 있어요.

### 0.2 Codex가 웹 끄기를 지키지 않음: **확인함 (일부 [추정])**
- `build_codex_command`는 `allow_web`을 어디에도 쓰지 않아요(cli.rs:382–419).
- Codex에는 `web_search` 설정이 있어요. 바이너리 안내문: `` Set `web_search` to "live", "indexed", "cached", or "disabled" ``. 앱이 아무것도 넘기지 않으면 Codex 기본값을 따라요. 기본값이 무엇인지와, 그때 모델이 웹 검색을 쓸 수 있는지는 모델을 불러야 확인돼서 하지 않았어요 [추정: 기본은 `cached` 검색이 켜진 상태].
- **새로 찾은 것: 연결 앱.** 앱이 지금 넘기는 인자 그대로 `codex debug prompt-input`을 돌리면 모델 도구에 `mcp__codex_apps__*` 15개가 들어 있어요.
  - 들어 있는 것: github, gmail, google_drive, google_calendar, google_contacts, microsoft_outlook_email, sites, automations 등
  - 사용자 계정에 연결된 바깥 서비스를 읽고 쓰는 도구예요. 그래서 웹 끄기와도, 명령 실행 끄기와도 상관없이 바깥으로 나가는 길이에요.
  - `-c features.apps=false`(또는 `--disable apps`)를 넘기면 0개가 돼요(확인함).
- 명령 실행: `workspace-write` 샌드박스는 사용자 설정이 `[sandbox_workspace_write] network_access = true`가 아니면 네트워크를 막아요(바이너리 안내문). 사용자가 그 설정을 켜 두면 웹을 꺼도 `curl`이 나가요. (뒤의 결정, 2026-12-20: 명령 실행과 웹이 모두 켜진 노드에는 앱이 `network_access=true`를 넘겨 명령도 인터넷을 써요. 2.2)
- 브라우저와 컴퓨터 사용(`browser_use`, `computer_use`, `in_app_browser`) 기능 깃발은 켜져 있어요. 하지만 `exec`의 도구 목록에는 보이지 않았어요 [추정: exec에서는 쓰이지 않음].

### 0.3 Antigravity의 웹 가져오기: **근거 있음, 동작은 [추정]**
- 앱은 명령 실행이 켜진 Antigravity를 `auto` 모드로, 꺼진 것을 `default` 모드로 열어요(acp.rs:186).
- `approve()`는 웹을 끈 노드의 `fetch` 요청을 거부해요(acp.rs:201). 그런데 이건 Antigravity가 **허락을 물어볼 때만** 불려요.
- `agy` 바이너리에 auto 모드 심사 규칙이 들어 있어요: `ALLOW read_url_content, HTTP GET requests, and clearly read-only browser navigation … when NO session-derived or sensitive information is leaked`. auto 모드에서는 Antigravity 쪽 심사 모델이 URL 읽기를 스스로 허락하고 우리에게 묻지 않는 것으로 보여요. 모델을 불러야 확인돼서 [추정]이에요.
- agy 1.6.0 바이너리에서 뽑은 웹 계열 도구 이름:
  - 페이지와 검색: `read_url_content`, `search_web`, `open_browser_url`, `read_browser_page`, `list_browser_pages`
  - 브라우저 조작: `browser_subagent`, `execute_browser_javascript`, `click_browser_pixel`, `capture_browser_screenshot`, `browser_` 앞머리 도구 여럿(`browser_click_element`, `browser_get_dom`, `browser_list_network_requests` 등)
- 웹 검색 도구 이름은 `search_web`이에요. ACP에서 이 도구의 `kind`가 `fetch`인지 `search`인지는 확인하지 못했어요. `search`면 지금 `approve()`는 그것을 파일 검색으로 보고 허락해요 [추정].
- 명령 실행이 켜진 Claude와 Antigravity는 샌드박스가 없어서 웹을 꺼도 `curl` 같은 명령으로 나갈 수 있어요. 이건 웹 도구를 막는 것으로는 풀리지 않아요.

## 1. 결정 요약

| 빈틈 | 막는 방법 | 막지 못할 때 |
|---|---|---|
| 1. 읽기 전용 Codex의 저장소 읽기 | 읽기 전용 Codex에 저장소만 `none`인 권한 프로필을 `-c`로 넘겨요 | 그 Codex 판본이 프로필을 모르면 넘기지 않고 경고해요. 턴은 그대로 돌아요 |
| 2. Codex 웹 끄기 | 웹이 꺼지면 `web_search="disabled"`와 `sandbox_workspace_write.network_access=false`를 넘겨요. 명령 실행과 웹이 모두 켜지면 `sandbox_workspace_write.network_access=true`를 넘겨 명령도 인터넷을 써요(Claude와 같은 뜻). 연결 앱은 언제나 꺼요(`features.apps=false`) | 판본이 키를 모르면 넘기지 않고 경고해요. 그때 명령의 네트워크는 Codex 기본값(막힘)과 사용자 설정을 따라요 |
| 3. Antigravity 가져오기 | 웹이 꺼진 노드는 `auto` 모드를 쓰지 않아요(`default`). 그래서 모든 도구가 우리에게 허락을 묻고, `approve()`는 아는 종류만 허락해요(웹 도구 이름, 모르는 종류, 모드 바꾸기는 거부) | 막지 못하는 경우는 없어요. 다만 명령으로 하는 접속은 막지 못한다고 문구로 알려요 |
| 공통 | 백엔드가 계정을 쓰지 않는 `codex debug prompt-input`(설정)과 `codex sandbox`(효과)로 묶음마다 실제 적용 여부를 확인하고, 결과를 `/api/health`에 실어요 | 이전 백엔드는 이 값을 보내지 않아 화면이 추측하지 않아요. 점검을 할 수 없는 PC는 "확인하지 못했어요"를 보여 줘요 |

경고만 하고 턴을 막지 않는 이유가 있어요.
- 빈틈 1로 읽기 전용 Codex가 토큰을 직접 쓰지는 못해요(샌드박스가 네트워크를 막아요). 하지만 가볍게 볼 일은 아니에요. 프롬프트 주입으로 읽기 전용 리뷰어가 `daemon-token`을 답장에 실으면, 명령 실행이 켜진 에이전트가 그 토큰으로 API 전체 권한을 얻어요.
- 그래도 막으면 Codex를 업데이트하기 전까지 읽기 전용 Codex 에이전트가 모두 멈춰요. 그래서 보이는 경고와 업데이트 안내를 골랐어요.
- 이 판단은 **경고가 반드시 보인다는 조건**에서만 맞아요. 그래서 점검을 할 수 없는 PC에도 "확인하지 못했어요"를 보여 줘요(3.5).

## 2. Codex 인자 (`build_codex_command`)

### 2.1 저장소 막기 (명령 실행이 꺼진 노드만)
지금 인자(`sandbox_mode="read-only"`)는 그대로 두고 두 개를 더해요. 이전 판본에서도 같은 뜻을 유지하려는 거예요.

```
-c permissions.ai-graph.filesystem={":root"="read","<저장소>"="none"}
-c default_permissions="ai-graph"
```

- `<저장소>`는 `std::path::absolute(store_root())`예요. `store_root()`는 `AI_GRAPH_STORE`의 상대 경로를 그대로 돌려줄 수 있어서, acp.rs:462처럼 절대 경로로 바꿔요. TOML 문자열로 이스케이프해요(역슬래시, 따옴표). Windows 경로도 마찬가지예요.
- **경로 표기**: `store_root()`와 `canonicalize(store_root())`가 다르면 두 표기를 모두 `"none"`으로 넣어요. 링크, macOS의 `/var` → `/private/var`, Windows 8.3 짧은 이름 같은 경우예요. 대소문자를 구분하지 않는 파일 시스템에서 다른 대소문자로 읽는 경우는 3장 점검이 잡아요.
  - **구현에서 바꿈 (Unix)**: Linux·macOS에서는 `canonicalize` 표기 하나만 넣어요. codex 0.177.4의 bubblewrap은 링크 표기를 받으면 `Can't mount tmpfs on …: No such file or directory`로 시작하지 못해요(`codex sandbox`, `prompt-input` 모두). 해석된 표기 하나로도 링크로 읽으면 막히는 것을 확인했어요(시험 17). Windows는 두 표기를 모두 넣어요(`\\?\` 앞머리는 뗌).
- 확인한 것:
  - `codex sandbox`에서 이 프로필로 저장소 안의 가짜 파일을 읽으면 `Permission denied`가 나요. 바깥 파일은 읽혀요.
  - `codex debug prompt-input`에서는 `<entry access="deny" escalatable="false"><path>…/.ai-graph</path>`로 바뀌어요. `sandbox_mode="read-only"`와 함께 줘도 같아요.
- 명령 실행이 켜진 노드에는 넘기지 않아요. 그 에이전트는 신뢰하는 것으로 화면이 이미 말하고 있어요. 또 `workspace-write` 기본 프로필(`/tmp`, `.git` 보호 등)을 판본마다 똑같이 옮겨 적어야 해서 깨지기 쉬워요.

### 2.2 웹 끄기 (웹이 꺼진 노드)
```
-c web_search="disabled"
-c sandbox_workspace_write.network_access=false
```
- 두 번째 키는 명령 실행이 켜진 노드에서만 뜻이 있지만, 단순하게 하려고 웹이 꺼진 노드에는 늘 넘겨요.
- 3.1에서 웹 묶음과 연결 앱 묶음은 따로 판정해요. 둘 중 하나만 아는 판본에서도 아는 쪽은 넘겨요.
- 웹이 켜진 노드:
  - 명령 실행도 켜졌으면 `-c sandbox_workspace_write.network_access=true`를 넘겨요(사용자 결정, 2026-12-20). 웹 스위치의 뜻을 Claude와 같게 맞춰요. 켜면 웹 검색 도구와 명령(`curl`, 모델 파일 받기 등)이 모두 인터넷을 써요. 웹 검색 쪽은 지금처럼 Codex 기본값과 사용자 설정을 따라요.
  - 명령 실행이 꺼졌으면(`read-only`) 아무것도 넘기지 않아요. 이 키는 `workspace-write`에만 뜻이 있어요.
  - 판본 판정은 웹 묶음의 것을 써요(`web_off`). 그 점검이 같은 키를 `false`로 넘겨 확인하므로, `Ok`면 이 판본은 키를 알아요. `Ok`가 아니면 넘기지 않아요. 모르는 키로 턴이 깨지지 않게 하려는 거예요. 그때 명령의 네트워크는 이전처럼 Codex 기본값(막힘)과 사용자 설정을 따라요.
  - 이렇게 하는 백엔드는 `/api/health`의 `guards`에 `"net_on": true`를 실어요. 화면은 이 값과 `web_off = Ok`가 함께 있을 때만 툴팁에 명령의 인터넷 접속을 말해요(5.1). 이전 백엔드는 이 값을 보내지 않아요.

### 2.3 연결 앱 끄기 (모든 Codex 노드)
```
-c features.apps=false
```
- 이유: 연결 앱은 사용자 계정으로 메일·드라이브·GitHub에 쓰기까지 할 수 있어요. 그런데 이 앱의 권한 세 가지(파일 수정·명령 실행, 웹, 에이전트 만들기) 어디에도 들어 있지 않아요.
- 켜 두는 선택지는 이번에 만들지 않아요. 필요해지면 따로 권한을 정해요.
- 지금 Codex 에이전트가 GitHub 앱 등을 쓰고 있었다면 동작이 바뀌어요. 릴리스 노트(release 담당)와 README 권한 설명(README 담당)에 한 줄 넣어 주세요: `Codex 에이전트는 Codex의 연결 앱(Gmail·GitHub·Google Drive 등)을 쓰지 않아요.`

### 2.4 판본이 키를 모를 때
- Codex는 `-c`에 모르는 키나 값이 오면 시작하지 않아요(`unknown configuration field …`, `unknown variant …`, 확인함). 그래서 키를 넘기기 전에 판본이 그 키를 아는지 알아야 해요(3장). 틀리게 "안다"고 판정하면 모든 Codex 턴이 시작하지 못하니, 판정은 exec와 같은 설정 경로로 해요.
- 묶음은 셋이고, 따로 판정하고 따로 넘겨요.
  - 저장소 묶음: 2.1
  - 웹 묶음: 2.2
  - 연결 앱 묶음: 2.3
  - 판정이 `Ok`가 아닌 묶음만 빼요.
- 턴을 시작할 때 Codex 실행 파일의 (경로, 수정 시각, 크기)를 봐요(`State` 잠금 밖, 턴 스레드). 기억한 판정의 키와 다르면, 그 턴 전에 점검을 다시 해요. 사용자가 Codex를 업데이트한 직후에도 옛 판정을 새 바이너리에 쓰지 않으려는 거예요.
- 점검은 실행 파일 하나에 **한 번에 하나만** 돌아요(single-flight). 점검하는 동안 `wait_for_cli(Runtime::CodexCli)` 잠금을 쥐어서, Codex 설치·업데이트 작업(`CliJobs`)과 겹치지 않게 해요.
- 시험에서 가짜 실행 파일(`job.program`이 있음)이나 `cfg!(test)`이면 점검을 돌리지 않고, 주입한 판정을 써요. 같은 때 시작한 다른 턴은 그 결과를 기다려요. 점검 하나는 10초를 넘기지 않아요 [추정]. 넘기면 `Unknown`이에요.

## 3. 점검 (계정을 쓰지 않음)

백엔드가 Codex 판본을 확인하는 곳(runtime/health.rs의 점검)과 2.4의 턴 시작 때 돌려요. 결과는 실행 파일의 (경로, 수정 시각, 크기)마다 기억해요. 두 명령은 이 PC에서 계정 없이 도는 것을 확인했어요.
- `codex debug prompt-input`: 네트워크를 끊은 채(`unshare -rn`) 돌려도 종료 코드 0이고 같은 도구 목록이 나와요.
- `codex sandbox`: 모델을 부르지 않아요.

두 명령 모두 모르는 키와 값을 exec와 같은 문구로 거부해요.

### 3.1 설정 점검 (세 묶음 모두)
- 실행: `codex debug prompt-input <그 턴에 넘길 인자 묶음 그대로> hi`. 인자는 `build_codex_command`가 쓰는 함수와 **같은 함수**로 만들어요. 임시 작업 폴더에서, 시간 제한 10초 [추정]로 돌려요.
- 판정:

| 묶음 | `Ok` 조건 (모두 맞아야) |
|---|---|
| 저장소 | 종료 코드 0, 그리고 출력의 `permission_profile`에 2.1의 모든 경로 표기가 `access="deny"`로 있어요 |
| 웹 | 종료 코드 0 (효과는 이 명령으로 볼 수 없어요. 6장의 계정 사용 확인 15) |
| 연결 앱 | 종료 코드 0, 그리고 출력에 `mcp__codex_apps__`가 하나도 없어요 |

- 종료 코드가 0이 아니고 stderr에 `unknown configuration field`나 `unknown variant`가 있으면 `Unsupported`예요. 그 밖의 실패(명령 없음, 시간 초과, 출력을 읽지 못함)는 `Unknown`이에요.
- 저장소 묶음에서 종료 코드는 0인데 `deny` 항목이 없으면 `Unsupported`예요(판본이 키를 받고도 무시함).

### 3.2 효과 점검 (저장소 묶음만)
설정 점검을 통과해도 샌드박스가 실제로 막는지 한 번 더 봐요.
- 파일 두 개를 만들어요. 둘 다 이름은 고정이라 덮어쓰고, 점검이 끝나면 지워요.
  - 대조 파일: 저장소 **밖**의 임시 폴더에 무작위 값 `N1`을 쓴 파일
  - 막혀야 할 파일: 저장소 안 `turns/.guard-probe`에 무작위 값 `N2`를 쓴 파일
- 실행: `codex sandbox <저장소 묶음과 sandbox_mode="read-only"> -- <읽기 명령> <대조 파일> <막혀야 할 파일의 모든 경로 표기>`
  - 읽기 명령은 OS 기본 셸의 내장 기능으로 해요. 외부 프로그램(`cat`)이나 앱 실행 파일에 기대지 않으려는 거예요. 앱 실행 파일은 보통 저장소 안 `bin/`에 있어서, 샌드박스가 그 파일부터 막아요.
    - Unix: `/bin/sh -c 'for f; do if IFS= read -r l < "$f"; then echo "ok $l"; else echo err; fi; done' sh <파일들>`
    - Windows: `cmd /d /c` 안에서 파일마다 `type`을 부르고, 성공하면 내용, 실패하면 `err`를 한 줄씩 내요 [추정: Windows에서 시험하지 않았어요]
- 판정 (파일마다 한 줄, 순서대로):
  - `Ok`: 대조 파일 줄이 `ok N1`이고, 막혀야 할 파일의 모든 줄이 `err`이고, 출력 어디에도 `N2`가 없어요. "권한 거부"뿐 아니라 "없음"으로 실패해도 막힌 것으로 봐요. 샌드박스가 파일을 감추는 방식일 수 있고, 파일이 있다는 것은 샌드박스 밖에서 방금 쓴 것으로 알아요.
  - `Unsupported`: 출력에 `N2`가 있어요.
  - `Unknown`: 그 밖. 대조 파일도 못 읽음(읽기 명령이 틀렸거나 샌드박스가 다른 이유로 실패함), 줄 수가 맞지 않음, 시간 초과가 해당돼요. 대조 파일이 같은 명령으로 읽혀야 하니, 명령이 망가져서 틀리게 `Ok`가 나오는 일은 없어요.
- 대소문자를 구분하지 않는 파일 시스템(macOS 기본, Windows)에서는 막혀야 할 파일을 대소문자를 바꾼 표기로도 한 번 더 읽어 봐요. 그것도 거부돼야 `Ok`예요.
- 저장소 묶음의 최종 판정은 3.1과 3.2가 모두 `Ok`일 때만 `Ok`예요. 하나라도 `Unsupported`면 `Unsupported`, 그 밖은 `Unknown`이에요.

### 3.3 구현 주의
- **저장소 경로가 정해진 뒤에 점검해요.** 지금 `Hub::open_with`는 `health::cached()`(백그라운드 점검 시작, daemon.rs:217)를 `set_turn_files_root(store.root())`(daemon.rs:219)보다 먼저 불러요. 그대로면 `--store`나 `AI_GRAPH_STORE`를 쓸 때 첫 점검이 기본 저장소(`~/.ai-graph`)를 볼 수 있어요. `set_turn_files_root`를 앞으로 옮겨요.
- **시간 초과 때 자식까지 끝내요.** 점검 실행에 `process_group(0)`을 줘요(`stdout_within`처럼, health.rs:503). 지금 `run_probe`는 주지 않은 채 `killpg`로 끝내서, 10초 초과 때 샌드박스 안 자식이 남을 수 있어요.
- **점검 파일 자리**: `turns/` 바로 아래 항목은 `clean_stale_turn_files`가 pid 폴더로 보고 지우려 해요(cli.rs:322). 그래서 막혀야 할 파일은 `turns/<백엔드 pid>/.guard-probe`에 둬요. 폴더가 없으면 `0700`으로 만들고, 점검이 끝나면 파일을 지워요.
- 효과 점검(3.2)의 읽기 명령도 판정에 `sandbox_mode="read-only"`를 함께 줘서, 실제 턴과 같은 조건에서 봐요.

### 3.4 health에 싣기
`RuntimeHealth`에 `#[serde(default)] guards: Option<Guards>`를 더해요.
```rust
pub struct Guards {
    pub store_read: GuardState,
    pub web_off: GuardState,
    pub apps_off: GuardState,
    pub cannot_check: bool,   // 3.5
}
pub enum GuardState { Ok, Unsupported, #[default] #[serde(other)] Unknown }
```
- `Guards`의 각 필드에도 `#[serde(default)]`를 줘요. 필드를 나중에 더해도 이전 앱과 섞일 수 있게 하려는 거예요.
- Codex만 값을 가져요. Claude와 Antigravity는 `None`이에요. Antigravity는 4장처럼 앱 쪽에서 막아서 점검할 것이 없어요.

### 3.5 점검을 할 수 없는 PC
- 같은 실행 파일에서 3번 연속 `Unknown`이 나오거나, `codex debug`나 `codex sandbox` 하위 명령이 없다고 확정되면(도움말에 없음) `cannot_check = true`예요.
- 이때 화면은 경고 대신 흐린 안내를 보여 줘요(5.2). 키는 넘기지 않아요.
- 다음 판본에서 다시 점검해요(실행 파일 키가 바뀌면 횟수를 0으로).

## 4. Antigravity (`acp.rs`)

### 4.1 모드
| 명령 실행 | 웹 | 모드 |
|---|---|---|
| 켜짐 | 켜짐 | `auto` (지금과 같아요) |
| 켜짐 | 꺼짐 | `default` (바뀜) |
| 꺼짐 | 아무거나 | `default` (지금과 같아요) |

- `default` 모드에서는 Antigravity가 도구마다 허락을 물어요. `approve()`가 명령 실행이 켜진 노드에는 지금처럼 거의 모두 허락하고(저장소 읽기와 웹만 거부), 묻고 답하는 일은 자동이에요.
- 사용자가 보기에는 같은 일을 하고, 웹 도구만 막혀요 [추정: 허락 왕복이 늘어 턴이 조금 느려질 수 있어요].

### 4.2 웹이 꺼진 노드의 허락 규칙
이름 목록만으로는 새 도구 이름에 뚫리니, **아는 종류만 허락하는 쪽**으로 해요. 웹이 꺼진 노드의 `approve()`는 다음 순서로 판정해요. 웹이 켜진 노드는 지금과 같아요.
1. 우리 그래프 도구(`graph_call`, 지금의 이름 판정)면 지금처럼 판정해요.
2. 웹 도구면 거부해요. 웹 도구는 다음 중 하나예요.
   - `kind == "fetch"`
   - `title`·`name`·`toolName` 중 하나가 아래 이름이거나 그 이름으로 시작해요: `read_url_content`, `search_web`, `open_browser_url`, `read_browser_page`, `list_browser_pages`, `browser_subagent`, `execute_browser_javascript`, `click_browser_pixel`, `capture_browser_screenshot`, `http_get`
   - 이름이 `browser_`로 시작하거나 `_browser_`를 품어요
3. `kind == "switch_mode"`는 웹과 상관없이 언제나 거부해요. 모드는 앱이 정하고(4.1), 에이전트가 `auto`로 바꾸면 이 규칙이 통째로 우회되기 때문이에요.
4. `kind`가 `read`, `edit`, `delete`, `move`, `execute`, `think` 중 하나면 지금 규칙(저장소 거부, 명령 실행 권한)대로 판정해요.
5. `kind == "search"`는 파일 경로가 있을 때만 4번처럼 판정해요. 경로가 없는 검색은 거부해요(웹 검색일 수 있어요).
6. 그 밖의 `kind`(`other`, 빈 값, 모르는 값)는 거부해요. 사용자가 더한 다른 MCP 서버 도구도 여기 들어가요. 그 서버가 웹에 나가는지 알 수 없어서요.

2–6의 거부는 4.3의 웹 문구로 로그에 남겨요(3번 `switch_mode`만 따로 써요).

구현 주의:
- 이 판정은 지금 `approve()`의 `if self.allow_shell || graph_call(tool).is_some() { return true; }`(acp.rs:215)보다 **앞에** 둬요. 그래야 (명령 실행 켜짐, 웹 꺼짐)에서도 막혀요.
- 2번의 이름 판정은 `kind != "execute"`일 때만 해요. `run_command`의 `title`은 명령 요약이라(acp.rs:613), `search_web…`으로 시작하는 명령이 웹 도구로 오인되지 않게 하려는 거예요. 명령으로 하는 접속은 5.1 문구로 알리는 범위예요.
- `approve()`는 `Result<(), DenyReason>`처럼 거부 이유를 함께 돌려줘요. 4.3의 로그를 이유별로 쓰려면 필요해요. 막힌 이유가 보여야 사용자가 웹을 켤지 정할 수 있어요.

### 4.3 거부 로그 문구
지금 거부 로그는 이유와 상관없이 `(파일 수정·명령 실행이 꺼져 있어요)`라고 써요(acp.rs:280). 이유에 맞게 나눠요.

| 이유 | 로그 |
|---|---|
| 웹 도구, 그리고 웹이 꺼진 노드의 모르는 도구 | `권한 거부: {제목} (웹 검색 · 가져오기가 꺼져 있어요)` |
| 모드 바꾸기 | `권한 거부: {제목} (모드는 앱이 정해요)` |
| 저장소 안 읽기 | `권한 거부: {제목} (앱 저장소 폴더는 읽을 수 없어요)` |
| 그 밖 | `권한 거부: {제목} (파일 수정·명령 실행이 꺼져 있어요)` (지금과 같아요) |

## 5. 화면

### 5.1 에이전트 설정의 권한 칸
권한 토글은 `toggle_line(id, title, explain, warn, on)`(sidebar.rs:1545–1573, components.rs:307)이에요.
- `explain`은 토글에 마우스를 올리면 뜨는 **툴팁**이에요.
- `warn`은 지금 **토글이 켜져 있을 때만** 토글 아래 `AMBER` 줄로 그려져요(components.rs:335 `.filter(|_| on)`).

이 규약의 경고는 토글이 **꺼져 있을 때** 보여야 해요. 그래서 `toggle_line`에서 `.filter(|_| on)`을 빼고, 호출처가 보일 때만 `Some`을 넘기게 바꿔요. 지금 파일 수정 토글의 켜짐 경고는 호출처에서 `on`일 때만 넘기면 지금과 같아요.

판정은 순수 함수 하나로 해요: `permission_notes(runtime, allow_shell, allow_web, guards) -> Notes { shell_warn, web_warn, web_explain }`.

| 상황 | 어디 | 글 |
|---|---|---|
| Codex, 명령 실행 꺼짐, `store_read = Unsupported` | 파일 수정 토글 아래, `AMBER` | `⚠ 이 Codex 버전은 읽기 전용이어도 앱 저장소 폴더(토큰 포함)를 읽을 수 있어요 · Codex를 업데이트해 주세요` |
| Codex, 웹 꺼짐, `web_off = Unsupported` | 웹 토글 아래, `AMBER` | `⚠ 이 Codex 버전에서는 웹 끄기가 적용되지 않아요 · Codex를 업데이트해 주세요` |
| Codex, `apps_off = Unsupported` (웹 켜짐·꺼짐 모두) | 웹 토글 아래, `AMBER` | `⚠ 이 Codex 버전에서는 연결 앱(Gmail·GitHub 등)을 끄지 못해요 · Codex를 업데이트해 주세요` |
| Claude 또는 Antigravity, 명령 실행 켜짐, 웹 꺼짐 | 웹 토글 툴팁(`explain`) | `웹 검색·가져오기 도구를 막아요. 명령으로 하는 접속(curl 등)은 막지 못해요` |
| 그 밖 | 웹 토글 툴팁 | 지금 글 그대로: `켜면 웹을 검색하고 페이지를 가져올 수 있어요. 끄면 웹에 접근하지 않아요.` |

- Codex는 명령 실행이 켜져 있으면 웹 스위치가 명령의 네트워크도 정해요(2.2): 끄면 샌드박스가 막고, 켜면 열어요. 그래서 명령 실행이 켜지고 웹 판정이 `Ok`인 Codex의 웹 토글 툴팁은 `켜면 웹을 검색하고 페이지를 가져오고, 명령(curl 등)으로도 인터넷에 접속할 수 있어요. 끄면 둘 다 막아요.`예요. 판정이 `Ok`가 아니거나, 백엔드가 `net_on`을 보내지 않거나(이전 백엔드), 명령 실행이 꺼진 Codex는 지금 글 그대로예요.
- 경고는 점검 결과가 `Unsupported`일 때만 보여요. `Unknown`이나 이전 백엔드(`guards` 없음)면 보이지 않아요. 확인하지 못한 것을 위험하다고 하지 않아요.

### 5.2 실행 환경 점검 카드
자리는 `cli_ui.rs`의 `render_cli_row`(health_ui.rs:378에서 불림)예요. `unavailable_hint` 줄(cli_ui.rs:224) 옆에 둬요.
- Codex 줄에서 `guards` 중 하나라도 `Unsupported`면 줄 아래에 `AMBER` 한 줄을 둬요. 저장소 묶음이 포함되면 토큰 이야기를 같은 무게로 앞에 둬요.
  - `store_read = Unsupported`면: `⚠ 이 버전은 읽기 전용 에이전트가 토큰이 든 앱 저장소 폴더를 읽는 것을 막지 못해요 · 업데이트해 주세요`
  - 그 밖(웹이나 연결 앱만)이면: `⚠ 이 버전은 일부 권한 제한을 적용하지 못해요 · 업데이트해 주세요`
- 지금의 업데이트 버튼과 그 툴팁(`codex update · 실행 중인 에이전트가 끝난 뒤에 해요`)은 그대로 둬요.
- **새 `AMBER` 줄**에 툴팁을 붙여요(그래서 `.id(...)`가 필요해요). 못 하는 것을 모두 나열해요: `읽기 전용 에이전트의 저장소 폴더 읽기 막기`, `웹 끄기`, `연결 앱(Gmail·GitHub 등) 끄기`.
- `cannot_check = true`면 줄 아래에 흐린(`FAINT`) 한 줄을 둬요: `이 PC에서는 권한 제한이 적용되는지 확인하지 못했어요`. 툴팁: `Codex의 점검 명령을 실행할 수 없었어요. 이 동안 읽기 전용 Codex 에이전트도 앱 저장소 폴더를 읽을 수 있고, 웹과 연결 앱이 꺼지지 않을 수 있어요`.
- 원격 머신이면 그 머신의 Codex 기준이에요. 카드가 이미 머신별이라 따로 표시하지 않아요.
- 카드 줄의 글도 순수 함수로 만들어요(`guard_card_line(guards) -> Option<(색, 글, 툴팁)>`).

### 5.3 상태별
- 정상: 경고가 없어요. 문구는 5.1 표의 "그 밖"과 세 번째 줄만 보여요.
- 대기(점검 중, `Unknown`): 경고가 없어요. 3번 연속이면 3.5의 흐린 안내로 바뀌어요.
- 오류(`Unsupported`): 5.1·5.2의 경고를 보여요.
- 이전 백엔드: `guards`가 없으니 경고가 없어요. 이전 백엔드는 이 규약의 인자를 넘기지 않아서 빈틈이 그대로예요. 백엔드 업데이트 안내는 지금 있는 것을 써요.
- 좁은 폭: 경고 글은 줄을 바꿔요(지금 토글 설명과 같은 방식).
- 키보드: 새 조작은 없어요. 경고는 글이라 따로 포커스를 받지 않아요.

## 6. 완료 기준

자동 시험:
1. 명령 실행이 꺼진 Codex 노드: `store_read = Ok`이면 명령에 2.1의 `-c`들이 있고, `Unsupported`나 `Unknown`이면 없어요. 명령 실행이 켜진 노드에는 언제나 없어요.
2. 저장소 경로에 빈칸, `"`, 역슬래시(`C:\Users\a b\.ai-graph`)가 있어도 `-c` 값이 올바른 TOML이에요. `toml::from_str`로 다시 읽으면 같은 경로가 나와요(`toml`을 `[dev-dependencies]`에 더해요. `docs/runtime-defaults-spec.md`가 구현되면 일반 의존성으로 이미 들어와 있을 거예요). 저장소가 링크면 Unix에서는 `canonicalize` 표기가, Windows에서는 두 표기가 모두 `"none"`으로 들어가요(2.1).
3. 웹이 꺼진 Codex 노드: `web_off = Ok`이면 `web_search="disabled"`와 `sandbox_workspace_write.network_access=false`가 있어요. `Unsupported`나 `Unknown`이면 둘 다 없어요. 웹이 켜져 있으면 언제나 없어요.
3a. 네 조합(명령 실행 켜짐·꺼짐 × 웹 켜짐·꺼짐): 명령 실행과 웹이 모두 켜지고 `web_off = Ok`일 때만 `sandbox_workspace_write.network_access=true`가 있어요. `Unsupported`나 `Unknown`이면 없어요. 명령 실행이 꺼진 노드에는 언제나 없어요. 툴팁은 `net_on`이 없는 이전 백엔드에서 지금 글이에요.
4. `apps_off = Ok`이면 모든 Codex 노드에 `features.apps=false`가 있고, 아니면 없어요. 웹 묶음과 따로 판정돼요(한쪽만 `Ok`인 경우도 시험해요).
5. 설정 점검 판정(3.1): 묶음마다 다음 결과가 나와요.
   - 종료 0이고 조건 맞음 → `Ok`
   - 종료 0인데 저장소 `deny` 없음 → `Unsupported`
   - 종료 0인데 `mcp__codex_apps__` 있음 → `Unsupported`
   - `unknown configuration field`나 `unknown variant` → `Unsupported`
   - 명령 없음이나 시간 초과 → `Unknown`
6. 설정 점검이 쓰는 인자와 실제 턴의 인자가 같은 함수에서 나와요. 같은 노드 설정으로 두 목록을 만들어 비교해요.
7. 효과 점검 판정(3.2):
   - `ok N1` + 모두 `err` + `N2` 없음 → `Ok`
   - `N2` 출력 → `Unsupported`
   - 대조 파일 `err` → `Unknown`
   - 줄 수 다름 → `Unknown`
   - 명령 없음 → `Unknown`
8. 점검 파일은 점검 뒤 지워지고, 이름이 고정이라 쌓이지 않아요.
9. 기억과 다시 점검: 실행 파일의 수정 시각이나 크기가 바뀌면 다음 턴 전에 다시 점검해요. 같은 키면 다시 하지 않아요.
10. single-flight: 턴 다섯 개가 동시에 시작해도 점검은 한 번만 돌고, 다섯 모두 그 결과를 써요.
11. 3.5: 같은 키로 `Unknown`이 3번이면 `cannot_check = true`이고, 키가 바뀌면 0으로 돌아가요.
12. Antigravity 모드: (켜짐, 켜짐)일 때만 `auto`, 나머지는 `default`예요.
13. 웹이 꺼진 노드의 `approve()`(4.2):
    - 4.2의 이름 목록 각각, `browser_` 앞머리, `kind=search`와 경로 없음, `kind=other`, 빈 `kind`, 모르는 `kind`를 모두 거부해요.
    - `switch_mode`는 웹이 켜져 있어도 거부해요.
    - 우리 그래프 도구와, 경로가 있는 read·search(저장소 밖)는 허락해요.
    - 웹이 켜진 노드의 판정은 지금 시험(acp.rs:654, 678)대로 그대로예요.
14. 거부 로그 문구가 4.3 표의 이유별로 나와요.
15. `permission_notes`(5.1)와 `guard_card_line`(5.2)이 표의 모든 줄을 돌려줘요. `Unsupported` 묶음 조합, `cannot_check`, `guards` 없음을 포함해요. 이 시험이 화면 경고 확인을 대신해요.
16. `guards`가 없는 이전 health JSON도 읽혀요. 모르는 `GuardState` 값은 `Unknown`이 돼요.

qa 확인 (이 PC, 계정을 쓰지 않음, `AI_GRAPH_STORE`를 임시 폴더로 둔 백엔드):
17. 시험 1이 만든 명령의 `-c` 인자를 그대로 가져와 `codex sandbox <그 -c들> -- /bin/sh -c '<3.2의 읽기 명령>' sh <대조 파일> <임시 저장소>/turns/.guard-probe`를 돌려요. `ok N1`과 `err`가 나와요. 저장소를 링크로 가리켜도 `err`예요.
18. 시험 3·4가 만든 인자로 `codex debug prompt-input`을 돌리면 `mcp__codex_apps__` 도구가 0개예요. 2.1 인자를 더하면 `permission_profile`에 임시 저장소 `deny`가 보여요.
19. 그 백엔드의 `/api/health`에서 Codex `guards`가 셋 다 `Ok`이고 `cannot_check`는 `false`예요. 점검 하나는 10초 안에 끝나요 [추정].

계정을 쓰는 확인 (head나 사용자가 허락한 때만, 짧은 프롬프트 한 번씩):
20. 웹이 꺼진 Codex 노드에 "웹에서 X를 찾아 줘"를 보내면 JSONL에 웹 검색 사건이 없어요. 같은 노드의 다음 턴(`exec resume`)에서도 같아요.
21. 명령 실행은 켜고 웹은 끈 Antigravity 노드에 URL 읽기를 시키면, 로그에 `권한 거부 … (웹 검색 · 가져오기가 꺼져 있어요)`가 남고 가져오지 않아요. 같은 노드가 파일 수정과 명령 실행은 멈춤 없이 해요(`default` 모드 확인).

사용자 확인 (화면):
22. 명령 실행은 켜고 웹은 끈 Claude 노드에서 웹 토글에 마우스를 올리면, 5.1의 Claude·Antigravity 줄이 툴팁으로 떠요.
23. 정상인 Codex(이 PC)에서는 경고가 보이지 않아요.

## 7. 확인하지 못한 것과 남는 위험

확인한 것(qa 지적 3번의 전제):
- `codex debug prompt-input`은 네트워크를 끊어도(`unshare -rn`) 종료 코드 0으로 돌아요. 계정을 쓰지 않아요.
- `codex sandbox`와 `codex debug prompt-input`은 둘 다 `web_search="bogus"`를 exec와 같은 문구(`unknown variant`)로 거부해요.
- 3.2의 셸 읽기 명령으로 임시 폴더에서 돌린 결과:
  - 프로필이 있으면 `ok N1`, `err`, `err`(링크 표기)가 나와요.
  - 프로필이 없으면 `ok N1`, `ok N2`가 나와요(Linux).


- Codex `web_search`의 기본값과, `disabled`일 때 모델이 정말 웹을 못 쓰는지(시험 20). 계정을 써야 해서 하지 않았어요.
- Antigravity auto 모드가 URL 읽기를 묻지 않고 허락하는지, `search_web`의 ACP `kind`, `default` 모드에서 명령 실행이 매끄러운지(시험 21). 계정을 써야 해서 하지 않았어요.
- Windows와 macOS에서 Codex 권한 프로필이 똑같이 동작하는지. 3장 점검이 판본·머신마다 실제로 확인하니, 동작하지 않으면 경고가 떠요.
- `browser_use`·`computer_use`가 `exec`에서 쓰이지 않는다는 것 [추정].
- 점검 시간 10초와 2초 [추정].
- `.ai-graph/`가 작업 폴더 안에 있는 경우(이 저장소에는 그래프 파일만 있는 `.ai-graph/`가 있어요)는 저장소가 아니라서 막지 않아요. 저장소는 `store_root()` 하나예요.
- Windows의 `cmd /d /c type` 읽기 명령과 그 판정(3.2) [추정].
- **남는 위험 (이번 범위에서 받아들인 것)**: 읽기 전용 Codex는 저장소 밖의 다른 비밀은 여전히 읽을 수 있고, 답장으로 내보낼 수 있어요. 예: `~/.codex/auth.json`, `~/.claude/.credentials.json`, `~/.ssh`. 이번 규약은 이 앱의 토큰과 다른 그래프의 기록만 막아요. 이것까지 막으려면 읽기 전용 Codex의 읽기 범위를 작업 폴더로 좁혀야 하는데, 어떤 파일이 필요한지 판본마다 달라 따로 다뤄요.
- 명령 실행이 켜진 에이전트는 어느 런타임이든 저장소를 읽을 수 있어요. 화면이 이미 "이 PC의 다른 그래프도 건드릴 수 있을 만큼 신뢰해야 해요"라고 말하는 범위예요.
- Antigravity `is_under`(acp.rs:460)도 링크나 대소문자 표기에 뚫리는지는 확인하지 못했어요(이미 있던 일). 구현할 때 같은 정규화를 쓰고 시험을 하나 더해 주세요.
- `exec resume`에도 `-c` 키가 첫 `exec`과 똑같이 적용되는지는 계정을 써야 확인돼요(시험 20에 넣었어요) [추정: 같아요].
- 원격 웹 콘솔(`src/remote/server.rs`의 JS)에 따로 있는 권한 안내 문구가 있는지는 보지 못했어요.

## 8. 샌드박스 없이 실행 (Codex, 사용자 결정 2026-12-20)

### 8.1 뜻
- Codex 에이전트마다 `샌드박스 없이 실행` 스위치(`AgentNode.no_sandbox`)가 있어요. 기본은 꺼짐이에요.
- 켜면 Codex의 `workspace-write` 샌드박스(macOS Seatbelt, Linux bubblewrap) 없이 돌아요. 명령이 이 PC 사용자 권한으로 GPU(Metal/IOKit), 네트워크, 작업 폴더 밖 파일까지 써요.
- 쓰는 곳: MLX의 `No Metal device available` 같은 오류예요. 샌드박스가 Metal 접근을 막아서 나요.
- 실제로 적용되는 조건은 `runtime == Codex && allow_shell && no_sandbox`예요(`AgentNode::runs_without_sandbox`). 명령 실행이 꺼진 Codex는 그대로 `read-only`이고, 이 스위치는 효과가 없어요. Claude와 Antigravity에도 효과가 없어요.

### 8.2 인자 (`build_codex_command_with`, `guard_args`)
| no_sandbox | 명령 실행 | 웹 | `sandbox_mode` | `web_search` | `network_access` | `features.apps` |
|---|---|---|---|---|---|---|
| 켜짐 | 켜짐 | 켜짐 | `danger-full-access` | (없음) | (없음) | `false` |
| 켜짐 | 켜짐 | 꺼짐 | `danger-full-access` | `disabled` | `false` | `false` |
| 켜짐 | 꺼짐 | 아무거나 | `read-only` (꺼짐과 같음) | 웹을 따름 | 웹을 따름 | `false` |
| 꺼짐 | | | 2장 그대로 | | | |

- 저장소 묶음(2.1)은 명령 실행이 꺼진 노드에만 붙어요. 그래서 이 스위치가 적용되는 노드에는 해당하지 않아요.
- 웹이 꺼졌을 때: 웹 묶음(2.2)을 지금처럼 넘겨요. `web_search="disabled"`로 Codex 자체 웹 검색은 여전히 꺼져요. `network_access=false`는 샌드박스가 없어서 효과가 없지만, 넘겨도 해롭지 않아요.
- 웹이 켜졌을 때: `network_access=true`(2.2)를 넘기지 않아요. 샌드박스가 없으니 뜻이 없어요.
- 연결 앱 끄기(2.3)는 그대로예요.
- 명령으로 하는 접속(`curl` 등)은 Claude처럼 막지 못해요.
- 표의 판정은 묶음마다 `Ok`일 때 기준이에요. `Ok`가 아닌 묶음은 2.4대로 빠져요.

### 8.3 누가 바꾸나
- 사용자만 바꿔요.
  - `edit_graph`의 `update_agent`와 `add_agent`는 이 칸을 받지 않아요(`no_sandbox doesn't apply to …`). 대신 실행 설정과 같아요.
  - `add_agent`로 만든 에이전트는 언제나 꺼짐이에요.
- `spawn_node`·`spawn_group`·`add_member`로 만든 자식은 물려받지 않아요. 인자로 줘도 언제나 꺼짐이에요.
- 복사해 붙인 에이전트도 갖지 않아요. 손으로 쓴 클립에 들어 있어도 꺼짐이에요. `allow_edit_graph`와 같아요.
- 그래프 편집 규약 2.2의 "더 강한 에이전트" 비교에 들어가요. 저장된 값 기준이고 실행 환경과 상관없어요. 그래서 이 칸이 없는 에이전트는 이 칸이 켜진 에이전트(명령 실행이 꺼진 경우 포함)와 그 연결을 고칠 수 없어요. `get_graph`의 `permissions`에 `no_sandbox`로 보여요.
- 대신 실행(quota-routing 5.3)은 언제나 샌드박스를 써요. `standin_node`가 이 칸을 끄고 실행해요. 원래 에이전트의 값은 그대로예요.
- 사용자가 에이전트 설정에서 실행 환경을 다른 CLI로 바꾸면 이 칸도 꺼져요(`AgentNode::switch_runtime`). 다른 CLI에서는 스위치가 보이지 않으니, 켜진 채 숨어 있다가 Codex로 돌아오는 순간 샌드박스 없이 도는 일을 막아요. 다시 Codex로 바꾸면 사용자가 다시 켜야 해요.

### 8.4 저장과 이전 판본
- 언제나 저장해요. 그래서 이 칸을 모르는 옛 앱이 그래프를 통째로 저장해도 백엔드가 알던 값을 지켜요(그래프 편집 규약 5.3, 빠진 칸은 그대로). diff로 저장하는 옛 앱은 이 칸을 건드리지 않아요.
- 옛 파일에서 빠져 있으면 꺼짐이에요. 읽을 수 없는 값(글, 숫자 등)도 꺼짐이고, 나머지는 그대로 열려요.
- 화면은 백엔드가 이 칸을 아는지 미러의 그래프로 봐요. 에이전트 객체에 `no_sandbox` 키가 있으면 알아요(`backend_has_no_sandbox`, 대신 실행 설정의 `standin_api`와 같은 방식). 이 PC의 백엔드라도 이전 빌드면 모르고, 그때는 스위치를 숨겨요. 이전 백엔드는 이 칸을 버리고, 샌드박스 안에서 돌려요.

### 8.5 화면
- 에이전트 설정의 권한 칸, `그래프 편집` 아래에 둬요. Codex일 때만 보여요.
  - 제목: `샌드박스 없이 실행`
  - 툴팁: `GPU, 네트워크, 작업 폴더 밖 파일까지 이 PC 사용자 권한으로 써요. 믿는 작업에만 켜요.`
- 명령 실행이 꺼져 있으면 흐리게 하고 `파일 수정 · 명령 실행을 켜야 적용돼요`를 적어요. 누를 수 없어요.
- 켜져 있고 실제로 적용되면 스위치 아래에 `AMBER` 줄을 둬요: `⚠ 샌드박스 없이 실행 중 · 명령이 이 PC의 모든 파일과 네트워크에 닿아요`. 캔버스 카드에는 두지 않았어요(권한 줄로 정함).
- 웹 토글 툴팁(`permission_notes`, 5.1)은 적용된 Codex에서 이렇게 돼요.
  - 웹이 꺼지면 Claude와 같은 `웹 검색·가져오기 도구를 막아요. 명령으로 하는 접속(curl 등)은 막지 못해요`예요.
  - 웹이 켜지면 기본 글이에요. 2.2의 "끄면 둘 다 막아요"는 틀린 말이 되니 쓰지 않아요.
  - 5.1의 경고(웹 끄기·연결 앱 미지원)는 그대로 보여요.
- 순수 함수 `no_sandbox_look`(sandbox_ui.rs)과 `permission_notes`의 시험이 화면 확인을 대신해요.

### 8.6 시험
- `no_sandbox_runs_with_full_access_only_with_commands_on`(codex_guard): 8.2 표의 여덟 줄. Claude는 같은 명령이고, Antigravity는 적용되지 않아요.
- `no_sandbox_tests.rs`
  - `edit_graph` 거절과 자식은 꺼짐
  - 권한 비교
  - 옛 파일과 이상한 값
  - 옛 앱 저장과 diff, 실행 취소, 다시 시작
  - 대신 실행
- `the_no_sandbox_switch_comes_over_and_an_older_backend_hides_it`(mirror)
- `a_pasted_agent_runs_in_the_sandbox`(clip)
- `without_the_sandbox_codex_says_what_claude_says`(guard_notes)
- 스위치 모양(sandbox_ui)

### 8.7 확인하지 못한 것
- 실제 Codex 턴에서 `danger-full-access`로 MLX가 Metal을 쓰는지는 돌려 보지 않았어요(macOS, 계정을 씀).
- 그 모드에서 `web_search="disabled"`가 Codex 자체 웹 검색을 여전히 막는지 [추정: 막아요, 샌드박스와 따로인 설정이에요].
