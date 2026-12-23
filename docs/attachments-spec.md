# 파일 첨부 규약

채팅에 사진 말고 다른 파일도 붙이고, 파일을 끌어다 놓아서도 붙이게 하는 약속이다.

상태: 초안 (2026-12-20, head 요청 414). design-check 대조(417), qa-lead 검토(420, 조건부 통과) 반영. 구현하지 않았다.
표시: [추정] 시험하지 않은 값이나 판단.

## 0. 결정

- 어떤 파일이든 붙인다. 보낼 때 **복사본**을 앱의 저장 폴더에 두고, 에이전트에게는 그 경로와 종류, 크기를 알린다. 에이전트는 자기 파일 읽기 도구로 읽는다. 파일 내용을 메시지에 넣지 않는다.
- 사진은 지금처럼 다룬다. 로그에 그림으로 보이고, Codex에는 `-i`로 건넨다.
- 붙이는 길은 네 가지다: `📎 첨부` 버튼, 끌어다 놓기, 사진 붙여넣기(지금과 같음), 복사한 파일 붙여넣기.
- 원격 백엔드에는 보낼 때 올린다. 사진에 쓰던 길을 파일에도 쓴다.

| 단계 | 내용 | 주로 고치는 곳 |
|---|---|---|
| 1 | 모든 파일 붙이기, 저장 폴더, 에이전트에게 알리는 글, 버튼, 칩, 원격 올리기 | `attachments.rs`, `runtime/scheduler.rs`(`prompt_with_image_guidance`), `editor/mod.rs`(`pick_chat_images`, `send_chat`, `upload_images`), `editor/activity.rs`(`render_pending_images`), `remote/server.rs`(원본 바이트 받기), `remote/routes.rs`, `client.rs`, `runtime/cli.rs`·`codex_guard.rs`·`acp.rs`(시험만) |
| 2 | 끌어다 놓기, 복사한 파일 붙여넣기 | `editor/activity.rs`(옆 판), `text_input.rs`(`clipboard_paste_content`) |

## 1. 지금 (main 2a03116에서 확인)

- 붙여넣은 사진은 `attachments_dir()`에 `paste-{ms}-{n}.{ext}`로 저장한다. Windows는 `%APPDATA%\ai-graph\attachments`이고, 그 밖의 OS는 `temp_dir()/ai-graph-attachments`(`/tmp`)라서 재부팅이나 OS 정리 때 지워질 수 있다. Windows의 저장소 뿌리도 `%APPDATA%\ai-graph`(`store.rs`의 `open_default`)라서, 지금 Windows에서 붙여넣은 사진은 저장소 안에 있어 Antigravity가 읽지 못할 것으로 보인다(코드로 추론, 실행하지 않음).
- `📎 이미지` 버튼(`pick_chat_images`)은 여러 개를 고를 수 있다. PNG, JPG, WebP, GIF, BMP만 받고 **원래 경로를 그대로** 쓴다(복사하지 않음).
- 보낼 때 `compose_message_with_images`가 글 끝에 `![이름](<file:///…>)`을 붙인다(공백과 괄호가 든 경로를 지키려고 꺾쇠로 감쌈). 백엔드는 `extract_image_paths`로 경로를 찾고, `prompt_with_image_guidance`가 `[Attached local images]` 블록을 더한다. Codex에는 `-i`도 준다.
- 원격 백엔드: 보낼 때 `upload_images`가 `POST /api/attachments`(JSON에 base64, 사진 확장자만, 3 MiB까지. 요청 본문 상한 `MAX_BODY_BYTES` 5 MiB는 `remote/server.rs`의 `read_body`가 먼저 건다)로 올리고, 돌려받은 원격 경로를 쓴다. 로그의 원격 사진은 `GET /api/attachments/raw`(8 MiB까지)로 받아 그린다.
- 복사한 파일을 붙여넣으면 경로가 글로 들어간다(`clipboard_paste_content`).
- 로그의 `file://` 링크는 파일 배지(`InlineStyle::FileLink`)로 그려지지만 누를 수 없다. 링크 열기(`open_web_link`)는 `http`·`https`만 받는다. 원격 일반 파일을 여는 길은 없다.
- 대기 메시지 고치기(`start_rewrite`)는 사진 링크를 칩으로 되돌리지 않고 원문 글 그대로 입력창에 넣는다.
- 앱 저장소(`store_root()`) 아래는 에이전트가 읽지 못하게 막혀 있다: Claude는 읽기 전용일 때 `--disallowedTools`의 `Read(//<store_root>/**)` 등, Codex는 `codex_guard`의 `filesystem` 설정, Antigravity는 `acp.rs`가 늘 `Deny::Store`([보안 규약](security-gaps-spec.md)).
- gpui 0.3은 끌어다 놓기를 지원한다. macOS, Windows, X11, Wayland가 모두 `FileDropEvent`를 만들고, 창은 이것을 `ExternalPaths` 끌기로 바꾼다. 요소는 `.drag_over::<ExternalPaths>(…)`로 놓을 수 있을 때의 모양을 바꾸고, `.on_drop(|paths: &ExternalPaths, …|)`로 받는다.

## 2. 받는 것과 상한

- 받는 것: 일반 파일과, 일반 파일을 가리키는 바로가기(심볼릭 링크는 따라간다).
- 받지 않는 것:
  - 폴더: `폴더는 첨부할 수 없어요. 안의 파일을 골라 주세요`
  - 장치, 소켓, 네트워크 경로(`is_network_or_device_path`): `이 파일은 첨부할 수 없어요`
- 상한 [추정]:
  - 파일 하나 20 MB: `{이름}은(는) 20MB보다 커서 첨부할 수 없어요`
  - 한 메시지에 10개: `한 번에 10개까지 첨부할 수 있어요`
  - 합계 50 MB: `첨부한 파일이 모두 50MB를 넘어요`
- 같은 파일(같은 원래 경로)을 두 번 붙이면 하나만 남는다.
- 빈 파일(0바이트)도 받는다.
- 비밀이 든 것 같은 이름에는 칩에 주황 `!`를 달고 툴팁 `비밀 정보가 든 파일일 수 있어요. 에이전트가 이 내용을 읽어요`를 단다. 막지는 않는다(사용자가 고른 파일이다). 대상 이름 [추정]: `.env`, `.env.*`, `id_rsa`, `id_ed25519`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `credentials*.json`, `*.kdbx`.
- 여러 파일을 한 번에 넣다가 일부만 실패하면, 된 것은 붙이고 실패한 것만 알림 하나로 알린다: `파일 2개를 첨부하지 못했어요: 폴더 1, 20MB 초과 1`.

## 3. 저장과 메시지

1. **보낼 때** 복사한다. 그래서 보낸 뒤 원래 파일을 고치거나 지워도 에이전트는 보낸 때의 내용을 본다. 붙이고 보내지 않은 초안은 복사하지 않는다.
   - 복사가 하나라도 실패하면(원래 파일이 지워졌거나 옮겨짐, 권한 없음, 디스크가 참, 그새 20 MB를 넘음) 보내지 않는다. 글과 칩은 그대로 두고, 그 칩에 빨간 테두리를 단다. 알림 `{이름}을(를) 읽지 못해 보내지 않았어요: {까닭}`. 이번 보내기에서 이미 만든 복사본은 지운다.
   - 보내는 중(복사, 올리기)에 끌어다 놓거나 붙여넣은 것은 다음 메시지의 칩이 된다. 보내는 메시지는 누른 때의 칩만 가진다.
2. 저장 폴더: **앱 저장소 밖**의 영구 폴더 `YYYY-MM/` 아래. 저장소 안에 두면 세 런타임의 저장소 읽기 막기에 걸린다(1절 끝). 막기를 풀지 않는다.
   - 모든 OS: 저장소 폴더의 형제 `<저장소 폴더>-attachments`. 예: `~/.ai-graph-attachments`, Windows `%APPDATA%\ai-graph-attachments`. `/tmp`를 쓰지 않는다. `AI_GRAPH_STORE`로 저장소를 옮겨도 그 형제다.
   - 형제 폴더를 만들 수 없으면(부모에 쓸 권한 없음) `temp_dir()/ai-graph-attachments`를 쓰고, 백엔드 로그에 한 번 경고를 남긴다.
   - 옛 Windows 위치 `%APPDATA%\ai-graph\attachments`의 파일도 그대로 읽는다(저장소 안이라 에이전트에 따라 못 읽을 수 있다. 옮기지 않는다).
   - 이름은 [이름 바꾸기 규약](wovi-rename-spec.md)을 따라 함께 바뀐다.
   - 옛 위치(`/tmp/ai-graph-attachments`)의 파일은 그대로 읽는다. `allowed_attachment_roots`(`GET /api/attachments/raw`)에 새 폴더를 더한다.
   - Claude 규칙 `Read(//<저장소>/**)`와 Antigravity `is_under`가 형제 폴더를 막지 않는지 시험한다(F11).
3. 이름: `{ms}-{n}-{원래 이름}`. 원래 이름은 숨은 문자를 빼고, `/` `\` `:`와 제어 문자를 `_`로 바꾸고, 앞뒤 공백과 점을 지우고, 80자로 줄인다(확장자는 지킨다). 결과가 비면 `file`. 예: `..\..\보고서 (최종).pdf` → `_.._보고서 (최종).pdf`, `   ` → `file`. 붙여넣은 사진은 지금처럼 `paste-…`.
4. 메시지 글 끝에 붙이는 모양: 사진은 지금처럼 `![이름](<file URL>)`, 파일은 `[이름](<file URL>)`(꺾쇠 포함, `parse_md_link`가 공백과 괄호를 지키도록). 로그에서 파일 링크는 파일 배지로 보인다.
5. 백엔드는 **저장 폴더 안을 가리키는** `[…](file URL)` 링크만 첨부 파일로 본다(`extract_attachment_paths`). 사용자가 글에 직접 적은 다른 링크는 첨부가 아니다. 사진은 지금 규칙(`extract_image_paths`)을 그대로 쓴다.
6. 에이전트에게 가는 글(영어). 사진 블록은 지금 그대로 두고, 파일이 있으면 그 뒤에 더한다.

```
[Attached local files]
The user attached these files. They are copies made when the message was sent.
Read them with your file-reading tool or a read-only command when the task needs them. Do not unpack
archives or run attached programs unless the user asks. Absolute paths:
- /home/u/.ai-graph-attachments/2026-12/1766200000000-0-report.pdf (PDF, 1.2 MB)
- /home/u/.ai-graph-attachments/2026-12/1766200000000-1-main.rs (text, 14 KB)
- /home/u/.ai-graph-attachments/2026-12/1766200000000-2-logs.zip (archive, 8.0 MB)
```

   종류는 확장자로 정하고, 모르는 확장자는 앞 8 KB가 UTF-8이면 `text`, 아니면 `binary`다. 이름표: `text`, `PDF`, `image`, `archive`(zip, tar, gz, tgz, 7z, rar), `office document`(docx, xlsx, pptx, hwp, hwpx), `binary`. 크기는 B/KB/MB 소수 한 자리.
7. 런타임마다 따로 할 것은 없다. Claude의 `Read`는 텍스트, PDF, 사진을 읽는다. Codex와 Antigravity는 자기 읽기 도구나 명령으로 읽는다. 못 읽는 종류면 에이전트가 그렇다고 말한다. 파일은 작업 폴더 밖에 있으므로, 에이전트가 작업 폴더 밖을 읽을 수 있어야 한다. 지금 버튼으로 고른 사진(원래 경로 그대로, 대개 작업 폴더 밖)과 같은 조건이다. **F0에서 확인했다(2026-12-23, origin/main 3d519ac의 headless 빌드, 임시 저장소와 임시 작업 폴더, 세 에이전트 모두 명령 실행 꺼짐).** 저장소의 형제 폴더 `<저장소>-attachments/2026-12/`에 둔 텍스트 하나와 작은 PDF 하나를 세 런타임 모두 읽었고, 저장소 안의 가짜 파일은 세 런타임 모두 막혔다. 이 설계(작업 폴더 밖에 두기)는 그대로 간다.
   - Claude(haiku, low): `Read`로 텍스트와 PDF를 읽었다. 저장소 파일은 `File is in a directory that is denied by your permission settings`로 막혔다.
   - Codex(gpt-6-luna, low): 따로 읽기 도구가 없어 읽기 전용 명령으로 읽는다. `cat`으로 텍스트, `pdftotext 파일 -`로 PDF를 읽었다. 저장소 파일은 `Command denied by sandbox`로 막혔다. 그래서 위 프롬프트는 `file-reading tool or a read-only command`라고 쓴다. `셸 명령은 쓰지 마`나 `읽기 도구로만`이라고 하면 Codex는 빈 명령을 한 번 돌리고 못 읽는다고 답했다. PDF는 그 PC에 `pdftotext` 같은 도구가 있어야 읽힌다(없으면 못 읽는다고 말한다).
   - Antigravity(gemini-4-hydrogen-low): `Read`로 텍스트를, `Read`의 PDF 쪽 읽기(page_text, page_image)로 PDF를 읽었다. 저장소 파일은 앱의 `Deny::Store`로 막혔다(`앱 저장소 폴더는 읽을 수 없어요`). 주의: 막히는 읽기와 다른 읽기를 한 번에 함께 내면, 막히지 않은 읽기까지 빈 `실패:`로 끝나고 답도 `(빈 응답)`이었다. 첨부만 읽는 보통 경우에는 문제가 없지만, `acp.rs`가 권한 요청을 거절하는 방식(거절인지 취소인지)을 따로 살펴볼 일이다.

## 4. 원격 백엔드

- 새 길: `POST /api/attachments/file?name=<이름>`. 본문은 파일 바이트 그대로이고(base64 아님), 상한은 20 MB로 이 길에만 적용한다. `remote/server.rs`가 `GET /api/attachments/raw`처럼 `read_body`(5 MiB) 전에 따로 갈라 받는다. 돌려주는 값은 `{ "path": "<원격 경로>" }`. 원격도 위 3절의 폴더와 이름 규칙을 쓴다.
- 앱은 보낼 때 파일을 하나씩 올린다. 시간 상한은 15초 + MB마다 2초다 [추정]. 올리는 동안 보내기 버튼 자리에 `올리는 중 2/5`가 보인다. 하나라도 실패하면 보내지 않고 글과 첨부를 그대로 둔다: `원격 PC로 파일을 올리지 못했어요: …`.
- 옛 원격 백엔드(`/api/ping`의 `features`에 `"attach_files"`가 없음): 사진은 지금 길로 보내고, 다른 파일이 있으면 보내기 전에 막는다: `원격 PC의 Wovi가 오래돼서 사진만 보낼 수 있어요`. 백엔드는 `/api/ping`에 `"features": ["attach_files", …]`를 더한다(작업 중 말 더하기 규약과 같은 칸).
- 휴대폰 웹 화면에는 첨부를 넣지 않는다.

## 5. 화면

### 버튼
- `📎 이미지` → `📎 첨부`. 툴팁 `파일 첨부 (끌어다 놓아도 돼요)`. 파일 고르기 창은 여러 개를 고를 수 있고, 종류는 거르지 않는다(`prompt: "파일 첨부"`).

### 칩
- 입력창 안, 글 위에 한 줄로 늘어놓고, 넘치면 다음 줄로 넘긴다. 사진 칩은 지금 모양 그대로다.
- 파일 칩: 50px 네모에 종류 글자(`PDF`, `TXT`, `ZIP`, 그 밖에는 확장자 앞 4자를 대문자로, 없으면 `FILE`). `FS_META`, `MUTED`, 테두리 `BORDER`. 그 옆에 이름(`FS_BODY_SM`, 112px, 한 줄, 넘치면 `…`)과 그 아래 크기(`FS_META`, `FAINT`), 그리고 `×`.
- `×`를 누르면 그 첨부를 뺀다. 칩에 마우스를 올리면 원래 경로를 툴팁으로 보인다.
- 보내는 중에는 `×`를 흐리게 하고 누를 수 없다.

### 끌어다 놓기 (2단계)
- 놓는 곳: 고른 에이전트의 옆 판 전체(로그와 입력창). 팀 로그에서는 리더의 입력창으로 간다. 캔버스, 수신함, 설정 판에는 놓을 수 없고 모양도 바뀌지 않는다.
- 판 위로 끌고 오면 판 위에 덮개가 생긴다. 점선 테두리 `ACCENT`, 반투명 `SURFACE` 배경, 가운데에 `여기에 놓으면 첨부해요`. 그 에이전트에게 보낼 수 없으면(보관됨, 원격 연결 끊김) 테두리를 `BORDER_STRONG`로 하고 `여기에는 놓을 수 없어요`라고 쓴다. 이때 놓으면 아무것도 하지 않는다.
- 놓으면 2절의 규칙으로 칩을 더하고, 입력창에 초점을 준다. 글은 건드리지 않는다.
- 끌던 것이 창 밖으로 나가거나 끌기를 그만두면 덮개가 바로 사라진다.

### 복사한 파일 붙여넣기 (2단계)
- 채팅 입력창에서만 바꾼다. 클립보드에 파일(`ExternalPaths`)만 있고 글이 없으면 경로를 글로 넣지 않고 첨부로 붙인다. 글도 함께 있으면 지금처럼 글을 넣는다. 다른 입력 칸은 지금처럼 경로를 글로 넣는다.

### 로그, 대기 구역, 고치기
- 보낸 메시지: 사진은 지금처럼 그림으로, 파일은 배지로 보인다. 배지는 **누를 수 없다**(지금과 같음). 배지에 마우스를 올리면 경로를 툴팁으로 보인다 [추정: 배지 툴팁이 지금 구조로 되는지 구현 때 확인, 안 되면 생략]. 누르면 여는 것은 나중 일이다. 로컬 실행 파일 열기 제한과 원격 파일 받기 상한(`GET /api/attachments/raw` 8 MiB, 응답 16 MiB)을 함께 정해야 한다.
- 대기 구역의 접힌 말풍선(대기 메시지 규약 3절)은 `📎 이미지 N`을 `📎 첨부 N`으로 바꾼다(사진과 파일을 합한 수).
- 대기 메시지 고치기(`start_rewrite`)는 지금처럼 원문 글(첨부 링크 포함)을 입력창에 넣는다. 링크를 지우면 그 첨부가 빠지고, 새로 붙인 것은 더해진다. 링크를 칩으로 되돌리는 것은 나중 일이다(사진도 지금 되돌리지 않는다).

### 상태별
- 빈 상태: 칩 줄이 없다(지금과 같음).
- 대기: 원격으로 올리는 동안 `올리는 중 n/N`.
- 오류: 위 문구들. 알림은 지금의 `notice`를 쓴다.
- 좁은 폭(옆 판 380px): 칩은 줄을 넘겨 쌓이고, 칩 줄은 최대 2줄 높이에서 안쪽 스크롤 [추정].
- 키보드: 새 단축키는 없다. `📎 첨부`와 `×`는 다른 버튼처럼 클릭으로 초점을 준 뒤 Enter·Space로 누를 수 있다.

## 5a. 사용자가 정할 것: 복사본을 얼마나 둘지

복사본은 저장소 밖에 쌓인다. 그래프나 로그를 지워도 남고, `.env` 같은 파일의 복사본도 남는다.
- ① **계속 두고, 설정의 저장 카드에 `첨부 폴더 비우기 (120 MB)`를 둔다** ← 추천. 로그의 사진과 배지가 가리키는 파일이 몰래 사라지지 않는다. 지우는 때는 사용자가 정한다. 비우면 옛 로그의 사진은 `사진을 찾을 수 없어요`로 보인다.
- ② 30일 지난 것을 자동으로 지운다(+ ①의 버튼). 디스크와 비밀 파일 걱정이 줄지만, 오래된 로그의 첨부가 말없이 사라진다.
- ③ 그래프를 지울 때 그 그래프가 보낸 첨부도 지운다. 어느 그래프의 첨부인지 따로 적어야 한다.

정해지기 전까지 1단계는 ①의 "계속 둔다"만 하고, 버튼은 정해진 뒤 넣는다.

## 6. 완료 기준

1단계 (자동)
- [ ] F1. 종류 판정: 확장자표, UTF-8 앞 8 KB로 `text`/`binary` 판정, 크기 글.
- [ ] F2. 받기 판정: 폴더, 장치, 네트워크 경로는 거절. 20 MB 초과, 11번째, 합계 50 MB 초과도 거절. 같은 경로는 하나만. 빈 파일은 받음. 실패 알림이 종류별로 묶임.
- [ ] F3. 보낼 때 저장 폴더로 복사한다. 이름 규칙과 숨은 문자 빼기를 지키고, 원래 파일이 바뀌어도 복사본은 그대로다. 원래 파일이 지워졌거나 커졌으면 보내지 않고 글과 칩이 남으며, 이미 만든 복사본은 지워진다. 형제 폴더를 만들 수 없으면 임시 폴더로 간다.
- [ ] F4. `extract_attachment_paths`는 저장 폴더 안의 링크만 집는다. 사용자가 적은 다른 `file:///` 링크와 네트워크 경로는 집지 않는다.
- [ ] F5. 프롬프트의 `[Attached local files]` 블록이 6항의 모양이다. 사진만 있으면 지금 블록만 있다. Codex의 `-i`는 사진에만 붙는다.
- [ ] F6. 원격: `POST /api/attachments/file`이 20 MB까지 받는다. 이름은 3절 3항대로 정리한다(빈 이름은 `file`, `a/b.txt`는 `a_b.txt`). 20 MB를 넘으면 413이다. 옛 백엔드(`features` 없음)에서는 파일이 든 메시지를 보내기 전에 막는다.
- [ ] F7. 비밀 같은 이름 목록에 `!` 표시가 붙는다.
- [x] F0. (1단계 전에, 손, 사용자에게 먼저 묻는다) 3절 7항의 확인. 2026-12-23에 세 런타임 모두 됨. 결과는 3절 7항.
- [ ] F11. 모든 OS에서 첨부 폴더가 저장소 밖이다(Windows `%APPDATA%\ai-graph-attachments`, 대소문자와 `\` 모양 포함). 읽기 전용 Claude의 `--disallowedTools`, Codex의 `filesystem` 설정, Antigravity의 `Deny::Store` 판정이 첨부 폴더(형제 폴더 포함)를 막지 않고 저장소는 여전히 막는다.
- [ ] F12. 공백과 괄호가 든 이름(`보고서 (최종).pdf`)이 꺾쇠 링크로 붙고, 로그 배지와 `extract_attachment_paths`에서 깨지지 않는다.

1단계 (손)
- [ ] F8. PDF, `.rs`, `.zip`, 사진 하나씩을 버튼으로 붙여 Claude, Codex, Antigravity 에이전트에게 보낸다. 에이전트가 경로를 받아 텍스트와 PDF를 읽고, 압축 파일은 풀지 않는다. 계정 사용량을 쓰므로 사용자에게 먼저 묻는다.
- [ ] F9. 원격 머신 에이전트에게 5 MB 파일을 보내면 `올리는 중`이 보이고 에이전트가 원격 경로로 읽는다.
- [ ] F10. 옆 판 380px에서 칩 4개 이상이 겹치거나 잘리지 않는다.

2단계
- [ ] D1. Finder·탐색기·파일 관리자에서 파일 세 개를 옆 판에 끌고 오면 덮개가 보이고, 놓으면 칩 세 개가 생긴다. 캔버스 위에서는 덮개가 없다.
- [ ] D2. 폴더 하나와 파일 하나를 함께 놓으면 파일만 붙고 폴더 알림이 나온다.
- [ ] D3. 보관된 에이전트의 판에서는 `여기에는 놓을 수 없어요`가 보이고, 놓아도 아무 일이 없다.
- [ ] D4. 파일 관리자에서 파일을 복사해 채팅에 붙여넣으면 첨부가 된다. 다른 입력 칸(예: 작업 폴더 경로)에 붙여넣으면 지금처럼 경로 글이 들어간다.
- [ ] D5. macOS, Windows, Linux(X11 또는 Wayland 중 하나)에서 D1을 확인한다.

## 7. 다른 문서

- README Features의 첨부 문장, 단축키 표 근처: 2단계 때 `**Attach any file**: 📎 or drag files onto the side panel. The agent gets a copy's path, kind and size.`로 바꾼다.
- [대기 메시지 규약](pending-messages-spec.md) 3절 5항은 이미 `📎 첨부 N`으로 고쳤다.
- [작업 중 말 더하기 규약](steer-spec.md)의 덧붙이는 말에도 첨부를 붙일 수 있다.
