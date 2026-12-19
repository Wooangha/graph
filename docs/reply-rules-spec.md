# 답장 규칙: 하위 답을 다 받은 뒤에 답하기, 같은 답 두 번 보이지 않기

상태: 확정 (요청 248·262, head). design-check 대조(249), qa 검토(250, 260 조건부 통과)를 반영했어요. 구현은 10장의 네 단계로 나눠요.
구현 상태: 1–4단계 완료(3단계 앱 화면 포함). 남은 것: 5.2 Ctrl+F의 "사용자가 누른 것이 이겨요"(요청 336, 시험 27a). main의 4662167(`src/runtime/log_fold.rs`, `src/remote/server.rs`의 콘솔 JS, `src/runtime/types.rs`의 `push_log_with`)에 맞춰 5.2를 고쳤어요(요청 328).
범위: `reply_message`의 거절 규칙, 턴 끝 처리, 에이전트에게 주는 안내문, 활동 로그·그룹 피드·웹 콘솔의 답장 표시.
하지 않을 일: 요청 자료형(`Request`)에 새 필드나 새 enum 값 더하기, 기한 설정(`max_wait_min`) 바꾸기.
더하는 로그 필드: `LogEntry.turn_req`(5.2, 3단계), 로그 응답의 `folded_into`(5.2, 4단계). 둘 다 없으면 직렬화하지 않아요.
바꾸는 도구: `cancel_request`에 `stop_waiting` 인자(3.4), `send_message`·`post_group`에 `for_request` 인자(2.4).

## 0. 지금 상태 (코드 기준)

- 요청은 보낼 때 보낸 쪽이 처리 중인 요청(`NodeState::active`)을 `parent`로 가져요(`tool_send` tools.rs:107, `tool_post_group` tools.rs:448).
  - 부모의 `pending`은 열린 직속 자식 수예요(state.rs:133에서 늘고, 답이 오면 state.rs:189에서 줄어요).
  - `notify`와 `post_group`의 `fyi`는 요청을 만들지 않아요.
- **턴 끝의 자동 답**은 이미 `pending == 0`이고 이 요청의 읽지 않은 답장이 대기함에 없을 때만 해요(scheduler.rs:883 `unread_reply`, 884 `can_auto`). 하위 답을 기다리는 동안 마지막 글은 답으로 가지 않아요.
- **`reply_message`는 `pending`을 보지 않아요**(tools.rs:128 `tool_reply`). 그래서 하위 요청이 열린 채로 답할 수 있어요.
  - 그러면 하위의 답은 `route_reply_to_sender`(state.rs:177)에서 늦은 답장이 돼요.
  - 부모가 정상으로 답해 닫혔으면 보낸 쪽에게 턴을 줘요(54854dc 이후). 기한·중지·오류로 닫혔으면 `늦은 답장 … 기록만 남겨요`로 로그에만 남아요.
- 안내문:
  - 시스템 안내(state.rs:265): `Answer the request you are handling with reply_message, or simply end your turn with the answer as your final message.`
  - 요청마다 붙는 글(scheduler.rs:1487): `When you are done, answer with reply_message(request_id=…) or end your turn with the answer as your final message.`
  - 답장 턴의 글(scheduler.rs:1528): `Replies still pending for that request: N. Continue the work; if you are still waiting for other replies, end your turn.`
  - 마무리 턴의 글(scheduler.rs:1557, `finish_prompt`)
  - 어디에도 "reply_message로 답한 뒤 마지막 글을 어떻게 하라"는 말이 없어요.
- 활동 로그(activity.rs:1154 `prepare_activity_items`)는 **`Assistant` 다음에 같은 내용의 `ReplyOut`이 오는** 경우만 작은 배지(`ReplyDelivered`)로 합쳐요. 마지막 글이 자동 답이 될 때의 순서예요.
  - `reply_message`로 답하면 순서가 반대예요: 턴 중간에 `ReplyOut`이 남고, 턴 끝에 `Assistant`가 남아요. 그래서 둘 다 카드로 보여요. 사용자가 본 `→ 답장 보냄 · req 236` 카드와 바로 아래 `head` 카드가 이 경우예요.
- 웹 콘솔(remote/server.rs:490)은 로그 항목을 그대로 한 줄씩 그려요. 합치는 규칙이 없어요.

## 1. 결정 요약

| 질문 | 결정 |
|---|---|
| 1. 무엇을 "이 요청을 처리하며 보낸 것"으로 세나 | 그 요청을 `parent`로 가진 **열린 직속 요청**이에요. 지금의 `pending`과 같아요. `send_message`, `post_group`(fyi 아님), 막는 사용자 질문(`ask`, 구현되면)이 해당돼요. `notify`·fyi는 요청이 아니라 세지 않아요. 손자 요청은 직접 세지 않지만, 자식도 같은 규칙을 따르니 결국 모두 기다리게 돼요 |
| 2. 거절 | `reply_message`가 열린 직속 요청이 있는 요청에 답하려 하면 거절해요. 도구 결과에 기다리는 요청과 그 상태, 갈 길을 적어요. 사용자 요청도 같아요. **막는 기준은 요청 단위예요.** 1번 요청이 하위를 기다려도, 하위가 없는 2번 요청에는 바로 답할 수 있어요(2.4) |
| 2-1. 하위 요청을 어디에 붙이나 | 기본은 지금처럼 그 턴의 요청(`active`)이에요. 다른 열린 요청을 위한 것이면 `send_message`·`post_group`에 `for_request`로 밝혀요(2.4) |
| 3. 턴 끝 | 지금처럼 자동 답을 하지 않아요. 대신 로그에 `답장 N개를 기다려요` 줄을 남겨요. 답이 다 오면 지금처럼 답장 턴이 생기고, 거기서 답해요 |
| 4. 출구 | `cancel_request`로 거두기, 거둘 수 없으면 `cancel_request(id, stop_waiting: true)`로 기다리지 않기(3.4), 막는 질문은 `withdraw_questions`, 자식이 오류·기한·중지로 닫힘(답을 받은 것으로 봄), 사용자의 중지·대기 취소, 그래프의 응답 기한(`max_wait_min`), 턴 실패의 `[system_error]` 답이에요. 새 시간 제한은 만들지 않아요(4장) |
| 5. 같은 답 두 번 | (a) 안내문: 한 번만 답하고, `reply_message` 뒤에는 턴을 그냥 끝내거나 한 줄만 써요. (b) 화면: 같은 턴에서 답장이 나간 뒤의 마지막 글은 답장 카드 아래에 접어 `마무리 글 보기`로 둬요. 활동 로그, 그룹 피드, 웹 콘솔이 같은 판정 함수(`fold_marks`)를 써요. 웹 콘솔은 백엔드가 계산한 `folded_into`를 받아요 |

## 2. `reply_message` 거절 규칙

### 2.1 판정
`tool_reply(node, request_id, content)`에서 지금의 검사(있는지, 받는 쪽이 맞는지, 열려 있는지) 다음에 이 검사를 더해요.
- `open_children(request_id)` = `requests` 중 `open && parent == Some(request_id)`인 것이에요. 상태 알림(`notice`)은 요청이 아니라 들어가지 않아요.
  - 질문 규약(`docs/ask-user-spec.md` 2.3)이 구현되면 **기본값 질문**(답을 막지 않는 질문, `pending`에 넣지 않음)은 빼요. 막는 질문만 세요. 한 함수로 두고 `tool_reply`, `can_auto`, 3.1, `load_inner`가 모두 이 함수를 불러요.
  - 결과는 `id` 오름차순으로 정렬해요(`requests`는 `HashMap`). 글과 시험이 늘 같은 순서여야 해요.
- 비어 있지 않으면 답을 보내지 않고 `Err`를 돌려줘요. 요청은 열린 채로 둬요.
- **읽지 않은 답장도 막아요.** 턴이 도는 동안 자식이 먼저 답하면 자식은 닫히고 `pending`은 0이 되지만, 그 답은 아직 대기함(`InboxItem::Reply`, 상태 알림 아님)에 있어요. 이때 답하면 그 답을 읽지 않고 부모를 닫게 돼요. 자동 답이 `unread_reply`로 막는 것과 같은 조건(scheduler.rs:883, `has_unread_reply_for`)으로 거절하고, 글은 이래요:
  `Not sent: a reply for request {R} arrived that you haven't read yet ({id} from {name}). End your turn to read it, then answer.`
  열린 자식과 읽지 않은 답장이 둘 다 있으면 2.2의 글을 쓰고 끝에 이 문장을 한 줄 더해요: `A reply you haven't read yet is also waiting: {id} from {name}.`
- `pending` 숫자 대신 실제 열린 자식을 세요. 이전 판에서 저장된 `pending`이 어긋나 있어도 판정이 맞게 하려는 거예요.
- **자동 답(scheduler.rs:884 `can_auto`)과 3.1의 턴 끝 줄도 같은 `open_children` 계산을 써요.** 두 길이 다르게 세면, `pending == 0`인데 열린 자식이 있는 어긋난 상태에서 `reply_message`는 거절되고 자동 답은 나가 버려요.
- 저장된 상태를 불러올 때(`load_inner`) 요청마다 `pending`을 실제 열린 직속 자식 수로 다시 계산해요(사용자 질문 규약이 구현돼 있으면 그 규칙대로 기본값 질문은 빼요). 그 뒤로는 지금처럼 늘고 줄어요.
- 질문 규약(`docs/ask-user-spec.md`)의 `withdraw_questions: true`를 함께 주면, 그 처리(막는 질문 거두기)를 먼저 한 뒤 남은 열린 자식으로 판정해요. 그 규약이 아직 구현되지 않았으면 이 줄은 해당 없어요.
- 답하려는 요청이 지금 처리 중인 요청이 아니어도(예: 예전 요청에 늦게 답함) 같은 판정을 해요.

### 2.2 거절 글 (도구 결과, 에이전트가 읽음)
에이전트에게 가는 글은 지금 도구 글처럼 영어로 써요.

```
Not sent: request {R} still waits for replies to requests you sent for it:
- {id} to {name}: {state}
- …
Your final message in this turn won't be sent as the answer either.
End your turn now. Their replies start a new turn, and you answer {R} then.
To answer without them, take each back first with cancel_request(id). If cancel_request refuses because someone is working on it (or it went to another graph), use cancel_request(id, stop_waiting=true): it keeps working, you stop waiting, and its reply will only be logged. Questions to the user close with reply_message(..., withdraw_questions=true).
```

- 같은 턴에서 같은 요청에 두 번째로 거절되면 짧은 글을 써요: `Not sent: request {R} still waits for {id}, {id}. End your turn.` 같은 시도로 턴을 낭비하지 않게 하려는 거예요.
- 막는 질문 줄은 사용자 질문 규약이 구현된 뒤에만 나와요.

`{state}`는 하나만 써요. 위에서부터 먼저 맞는 것이에요.

| 상태 | 판정(지금 자료) | 글 |
|---|---|---|
| 받는 쪽이 지금 그 요청으로 일하는 중 | 받는 쪽 `status == Running && active == Some(자식)` | `working on it now` |
| 그 요청 아래에 열린 자식이 있음 | `open_children(자식)`이 비어 있지 않음 | `waiting for replies of its own` |
| 받는 쪽의 사용 한도 | `limit_notice::peer_limit(s, 자식.to, now)`이 `Some`이고 `known == true`이며, 자식이 아직 받는 쪽 대기함에 있음 | `held by a usage limit until {시각}` |
| 그 밖(대기함에 있음) | 나머지 | `queued` |

- 순서가 중요해요. 자식을 이미 시작해 손자를 기다리는 에이전트가 한도에 걸려 있어도 `waiting for replies of its own`이 맞아요.
- `known == false`(시각을 모르고 다시 해 보는 중)면 한도 줄을 쓰지 않고 `queued`예요. 그 `until_ms`는 풀리는 시각이 아니라 다음 시도 시각이라서요.
- `{시각}`은 지금 상태 알림과 같은 `limit_notice::clock` 형식이에요(예: `Dec 20 02:24`).
- 뒤에 붙일 두 경우(지금은 `Request`에 자료가 없어요). 각 규약을 구현할 때 이 표에 더해요:
  - 막는 사용자 질문(`ask-user-spec`): `a question to the user, still unanswered`. `working on it now` 바로 아래예요.
  - 다른 그래프로 간 요청(`graph-links-spec`의 `out`): `sent to another graph`. 그 아래예요.

### 2.3 로그
- 거절된 `reply_message` 호출은 지금처럼 도구 실행 줄로만 남아요. 따로 시스템 줄을 남기지 않아요. 턴 끝 줄(3.1) 하나로 충분해요.
- 거절된 답의 내용은 어디에도 보내지 않아요. 에이전트가 나중에 다시 써서 답해요.

### 2.4 요청 단위와 하위 요청을 붙일 곳
**막는 기준은 요청 단위예요.** 판정은 답하려는 요청 `R`의 열린 직속 자식만 봐요. 같은 에이전트의 다른 요청이 무엇을 기다리든 상관없어요.
- 예: 사용자 요청 1을 처리하며 dev에게 하위 요청을 보냈고(1이 기다림), 그 사이 사용자 요청 2가 왔어요.
  - 지금 스케줄러는 요청 하나를 한 턴으로 꺼내요(`take_next_item`, scheduler.rs:1339). 그래서 2는 자기 턴(`active = 2`)을 받아요.
  - 2는 열린 자식이 없으니 `reply_message(2)`도, 마지막 글로 하는 자동 답도 바로 돼요.
  - 1은 dev의 답이 온 뒤 1의 답장 턴에서 답해요.

**하위 요청을 붙일 곳.** 한 턴은 요청 하나(또는 같은 요청 아래 답장 묶음, 상태 알림 묶음)를 다뤄요. 하지만 모델의 세션에는 다른 열린 요청의 맥락도 있어서, 2의 턴에서 1을 위한 일을 보낼 수 있어요. 그래서 이렇게 정해요.
- 기본: 지금처럼 그 턴의 요청(`active`)에 붙여요.
- `send_message`와 `post_group`(fyi 아님)에 선택 인자 `for_request: <id>`를 더해요. 그러면 그 요청에 붙여요.
  - 조건: `for_request`는 **나에게 온**(`to == 나`) **열린** 요청이고, 내가 이미 읽은 요청(`started_ms`가 있음)이어야 해요. 아니면 거절해요: `for_request {id} must be an open request sent to you that you have started`. 아직 대기함에서 읽지 않은 요청은 모델이 내용을 모르니 붙일 수 없어요.
  - 붙인 요청의 `pending`이 늘고(지금 `new_request`의 부모 처리 그대로), 그 요청은 이 답을 받을 때까지 답할 수 없어요.
  - **마무리 턴이 잡혀 있던 요청에 붙일 때**: R이 `finish_due == true`이고 내 대기함에 마무리 항목(`InboxItem::Request(R)`)이 있으면, 그 항목을 대기함에서 빼요. `new_request`가 `finish_due`를 `false`로 되돌리니(state.rs:135), 남겨 두면 그 항목이 새 요청처럼 원래 본문을 다시 보내요(scheduler.rs:1475–1490). 빼면 새 자식의 답이 답장 턴을 열고, 거기서 R에 답해요. 빼는 일은 `for_request` 처리 안에서만 해요(그 턴의 요청에 붙는 기본 경우는 그 턴이 이미 R이라 마무리 항목이 없어요).
  - `for_request`가 그 턴의 요청과 같으면 기본과 같아요.
- 턴에 요청이 없을 때(부모가 닫힌 늦은 답장 턴 등)는 지금처럼 부모 없는 요청이 돼요. 다만 `for_request`를 주면 그 요청에 붙여요.
- 안내문(5.1)에 한 줄을 더해요: `A request you send belongs to the request of this turn. If it is for another open request of yours, pass for_request=<id>.`
- 도구 설명(`src/mcp.rs`의 `tools/list` 스키마)에 인자를 더해요. 도구 호출을 로그에 보여 주는 `tool_brief`(src/runtime/cli.rs:424)는 `for_request`가 있으면 `→ req {id}`를 덧붙여요.

## 3. 턴 끝과 다시 깨우기

### 3.1 턴 끝
- 지금처럼 `pending > 0`이면 마지막 글을 답으로 보내지 않아요(scheduler.rs:883). 바꾸지 않아요.
- 그 턴이 처리하던 요청이 열린 채 `pending > 0`으로 끝나면, 그 에이전트 로그에 시스템 줄 하나를 남겨요.
  - `req {R}: 답장 {n}개를 기다려요 ({id} {이름}, {id} {이름}) · 다 오면 이어서 답해요`
  - 툴팁(활동 로그에서 이 줄에 마우스를 올릴 때): `기다리지 않게 하려면 이 에이전트를 멈추거나, 기다리는 요청을 받은 에이전트를 멈춰요`. 사용자가 쓸 수 있는 출구를 알려 주는 거예요.
  - 3개를 넘으면 처음 3개만 적고 `외 {k}개`를 붙여요. 순서는 `id` 오름차순이에요.
  - 자리: `end_turn_inner`에서 자동 답을 하지 않는 쪽 분기(scheduler.rs:882–890의 `can_auto`가 거짓인 쪽)예요. 그 턴의 요청은 734줄 `let active = n.active.take()`로 알아요.
  - `LogMeta { req_id: Some(R), turn_id: Some(그 턴), .. }`를 넣어요. 타임라인에서 로그로 옮겨 갈 때(`item_req_id`)도 맞아요.
  - 한도 상태 알림 턴(`limit_notice.rs`)이 "기다리기"로 끝나도, 그 턴의 `active`(알림의 부모)에 열린 자식이 있으니 이 줄이 남아요. 의도한 동작이에요. 알림 묶음이 부모 둘에 걸치면 `active`인 첫 부모만 적어요.
  - 기다리는 자식이 0개인데 자동 답이 없는 경우(읽지 않은 답장 때문)는 줄을 남기지 않아요. 곧 답장 턴이 와요.
  - `pending > 0`인 답장 턴이 끝날 때마다 이 줄이 다시 남아요. 의도한 동작이에요. 남은 수와 대상이 턴마다 바뀌니, 마지막 줄이 늘 지금 무엇을 기다리는지 보여 줘요.
  - 화면의 상태는 지금처럼 `응답 대기`예요(`refresh_status`).
- 이 줄 덕분에 사용자는 "왜 답하지 않았지"를 활동 로그에서 바로 알 수 있어요. 마지막 글이 답장처럼 보이는 혼란도 줄어요(5장의 화면 규칙과 함께).

### 3.2 다시 깨우기
- 바꾸지 않아요.
- 자식의 답이 오면 지금처럼 답장 턴이 생겨요(`wait_all_replies`면 다 모인 뒤 한 번이에요). 답장 턴의 글(4.2)이 남은 수를 알려 줘요.
- 마지막 답이 오면 그 턴에서 답해요. 자식이 거둬지거나 기한으로 닫혀 기다릴 것이 없어지면 지금의 마무리 턴(`finish_due`, `give_parent_a_turn`)이 생겨요.

### 3.3 출구 (부모가 답할 수 있게 되는 모든 길)

| 출구 | 동작 |
|---|---|
| 자식의 답 | `pending`이 줄어요. 0이면 답할 수 있어요 |
| 자식의 오류 답(`[system_error]`, 기한 `[timeout]`) | 답과 같아요. 지금처럼 `pending`이 줄어요 |
| `cancel_request(자식)` | 자식과 그 아래가 닫히고 `pending`이 줄어요(한도 규약 3장). 누군가 일하는 중이면 거절돼요. 그때는 기다리거나 아래 `stop_waiting`을 써요 |
| 그래프 응답 기한(`max_wait_min`) | 지금처럼 자식을 모두 닫고 `[timeout]` 답을 줘요. 한도로만 기다리는 시간은 세지 않아요 |
| 사용자의 중지·대기 취소·삭제·보관 | 지금 규칙대로 요청이 닫혀요 |
| `cancel_request(자식, stop_waiting: true)` | 3.4. 자식은 계속 일하고, 부모는 더 기다리지 않아요 |
| `reply_message(..., withdraw_questions: true)` | 막는 사용자 질문을 거두고 답해요(질문 규약) |
| 부모 쪽 턴 실패 | 지금처럼 `[system_error]`로 부모를 닫아요(scheduler.rs:862). 열린 자식의 답은 늦은 답장(로그만)이 돼요. 오류는 사용자가 보니 예외로 둬요 |

### 3.4 기다리지 않기: `cancel_request(id, stop_waiting: true)`
지금까지는 하위가 오래 걸리면 `reply_message`로 먼저 답할 수 있었어요. 이 규약이 그 길을 막으니, 모델 쪽 출구를 따로 둬요. 하위의 턴이 끝나지 않는 경우(턴 시간 제한은 기본 꺼짐, `max_wait_min` 기본 없음, 일하는 중이면 거두기 거절)에 대비한 거예요.
- 인자 `stop_waiting: true`를 주면 거두지 않고 **놓아줘요**.
  - 자식 요청은 열린 채 남고, 받는 쪽은 하던 일을 계속해요.
  - 자식의 `parent`를 지금의 `GONE` 표지(`detach_own_requests`와 같은 값)로 바꾸고, 원래 부모의 `pending`을 하나 줄여요.
  - 그 자식 아래 요청은 건드리지 않아요.
  - 그다음 `give_parent_a_turn(원래 부모)`(tools.rs:632)를 불러요. 거두기(`cancel_request`)가 하는 것과 같아요.
    - 놓아준 것이 마지막 자식이고, 지금 턴이 그 부모의 턴이면 `false`라 아무것도 하지 않아요. 그 턴에서 바로 답하면 돼요.
    - 다른 요청의 턴에서 놓아줬으면 부모에게 마무리 턴이 잡혀요. 그 턴에서 답이 나가요.
- 쓸 수 있는 때: `cancel_request`가 거절되는 두 경우예요. 그 요청이나 그 아래 요청을 누군가 일하는 중일 때(tools.rs:171–176, 526–539)와 다른 그래프로 간 요청(`out`)일 때요.
- 아무도 일하지 않는 요청에 `stop_waiting`을 주면 **거두기**가 돼요(놓아주지 않음). 결과 글도 거두기와 같아요: `Cancelled. {name} won't do it.` 결과 글로 실제로 무엇이 됐는지 모델이 알 수 있어요.
- 질문(`ask`)에는 쓰지 않아요. 질문은 `withdraw_questions`로 거둬요(거절 글은 지금과 같아요).
- 결과(놓아줬을 때): `{ "ok": true, "note": "You no longer wait for request {id}. {name} keeps working; its reply will only be logged." }`
- 놓아준 자식의 답이 오면 보낸 쪽 로그에만 남아요. `route_reply_to_sender`(state.rs:177)에서 **`parent == Some(GONE)`일 때만** 글을 이렇게 바꿔요: `늦은 답장 (req {id}, {who}) — 기다리지 않기로 한 요청이라 기록만 남겨요:\n{content}`. 사용자의 중지(`detach_own_requests`)로 놓아준 경우도 `GONE`이라 같은 글이에요. 부모가 기한·중지·오류로 닫힌 경우(`parent`가 실제 요청)는 지금 글(`원래 요청이 이미 끝나서 기록만 남겨요`) 그대로예요.
- 받는 쪽 로그에는 남기지 않아요. 받는 쪽은 할 일을 그대로 해요.
- 거절 글(`… is working on it now. Wait for its reply, or ask the user to stop it`)에 한 문장을 더해요: `Or stop waiting for it with cancel_request({id}, stop_waiting=true).` `out` 거절 글에도 같은 문장을 더해요.
- 한도 규약(`docs/quota-routing-spec.md`) 3장의 거절 표를 같이 고쳤어요.

## 4. 오래 막힐 때 (한도 등)

새 시간 제한은 만들지 않아요. 이유:
- 사용 한도로 막힌 자식은 시각을 알아요. 맡긴 에이전트는 한도 규약의 상태 알림 턴을 받고, 기다리거나 `cancel_request`로 다른 동료에게 줄 수 있어요. 끝없이 막히지 않아요.
- 시각을 모르는 막힘은 그래프의 응답 기한(`max_wait_min`)이 이미 풀어요. 기본값은 없음이고, `wait_all_replies` 노드는 120분이에요. 사용자가 원하면 그 칸에서 정해요.
- 사용자 질문으로 막힌 것은 사용자가 보고 있어요(질문 규약).
- 다른 그래프로 간 요청은 거둘 수 없어요(그래프 연결 규약 1차). `stop_waiting`(3.4), 기한, 사용자 중지가 출구예요.
- 하위의 턴이 끝나지 않는 경우(출력을 계속 내는 턴)는 `stop_waiting`이 모델의 출구이고, 사용자 중지가 사람의 출구예요. 3.1 로그 줄의 툴팁이 사람의 출구를 알려요.

화면에 더하는 것은 3.1의 로그 줄뿐이에요. 위로 올라가는 요청(사용자 요청 등)은 지금처럼 `응답 대기`로 보여요.

## 5. 같은 답이 두 번 보이지 않게

### 5.1 안내문 (a)
시스템 안내(state.rs:265)의 한 줄을 두 줄로 바꿔요.
```
- Answer each request once: with reply_message, or by ending your turn with the answer as your final message. Not both: after reply_message, end the turn without repeating the answer (one short line at most).
- You can't answer a request while requests you sent for it are still open: reply_message is refused and your final message is not sent. End your turn; their replies wake you, and you answer then. To answer without them, cancel_request them first (or cancel_request(id, stop_waiting=true) if the receiver is already working on it). Other requests you got are not held back by this: answer each when its own replies are in.
- A request you send belongs to the request of this turn. If it is for another open request of yours, pass for_request=<id>.
```

요청마다 붙는 글(scheduler.rs:1487):
```
When you are done, answer once: reply_message(request_id={r}), or end your turn with the answer as your final message. If you send requests for it, answer after their replies arrive.
```

답장 턴의 글(scheduler.rs:1528, 부모가 열려 있을 때):
- `pending > 0`: `Replies still pending for request {p}: {pending} ({id}, {id}…). You can't answer {p} until they arrive; do any other work, then end your turn.`
- `pending == 0`: `All replies for request {p} are in. Finish it: answer once, with reply_message(request_id={p}) or as your final message.`

마무리 턴의 글(`finish_prompt`, scheduler.rs:1557): `answer with` → `answer once with`로 바꾸고, 나머지는 그대로예요.

부모가 이미 닫힌 늦은 답장 글과 부모 없는 답장 글은 그대로예요.

도구 설명(`src/mcp.rs`의 `tools/list`). Codex·Antigravity는 시스템 안내를 세션 첫 턴에만 받으니, 이어 온 세션은 도구 설명으로 새 규칙을 알아야 해요.
- `reply_message`(src/mcp.rs:348): `Answer a request you received. Each request can be answered once. Refused while requests you sent for it are still open. After calling it, don't repeat the answer in your final message.`
- `send_message`·`post_group`의 `for_request`: `Optional. An open request sent to you that this one is for. Defaults to the request of this turn.`
- `cancel_request`의 `stop_waiting`: `Optional. If true and the request can't be cancelled because someone is working on it, stop waiting for it instead; its reply will only be logged.`

### 5.2 화면 (b): 마무리 글 접기
**먼저 고칠 것: 턴 끝 로그의 `turn_id`.** 지금 `end_turn_inner`는 상태를 `Idle`로 바꾼 뒤(scheduler.rs:737) 자동 답의 `deliver_reply`(886)와 초안 흘려 넣기(739)를 해요. `push_log_with`(types.rs:636)는 `Running`일 때만 `turn_id`를 넣으니 이 두 항목은 `turn_id = None`이에요. 턴 끝 경로에서는 그 턴의 `turn_seq`를 `LogMeta.turn_id`로 **명시해서** 넘겨요. 자동 답 `ReplyOut`, 초안에서 흘려 넣은 `Assistant`, 3.1의 시스템 줄 모두예요.

**판정**: 한 노드의 로그에서, 다음을 모두 만족하는 `Assistant` 항목을 그 턴의 **마무리 글**이라고 해요.
1. 턴의 답 자리에 있어요(마지막 도구 실행 뒤의 `Assistant`, 지금 `flush`의 `answers`). 그런 `Assistant`가 둘 이상이면 모두 묶어 마무리 글 하나로 봐요(순서대로 이어 붙임).
2. 그보다 앞에 같은 턴의 `ReplyOut`이 있고, **그 `ReplyOut`이 그 턴의 요청에 대한 답이에요**(`ReplyOut.req_id == 그 턴의 turn_req`). 그 턴의 어느 항목에도 `turn_req`가 없으면(이전 로그) 접지 않아요.
3. 그 뒤 같은 턴에 같은 내용의 `ReplyOut`이 오지 않아요. 자동 답으로 나간 글이면 지금처럼 그 글이 카드이고 답장은 배지예요.
4. 2와 3의 "같은 턴"은 **양쪽 `turn_id`가 모두 `Some`이고 같을 때만** 참이에요. 이전 로그처럼 둘 다 `None`이면 같은 턴으로 보지 않아요.

**그 턴의 요청: `LogEntry.turn_req`.** 답장 턴에서는 `ReplyIn`·`Error`의 `req_id`가 자식 요청이라, 로그만으로는 그 턴이 어느 요청의 턴인지 알 수 없어요. 그래서 가장 흔한 중복(답장 턴에서 `reply_message` 뒤 되풀이)을 접을 수 없어요. 새 선택 필드 `turn_req: Option<ReqId>`를 `LogMeta`와 `LogEntry`에 더해요(`None`이면 직렬화하지 않음). 턴을 여는 줄에 그 턴의 요청 id(`build_prompt`가 돌려주는 요청, 734줄의 `active`와 같음)를 넣어요.

| 턴 | 넣는 줄 | `turn_req` |
|---|---|---|
| 요청 턴 | `RequestIn`, 사용자 요청 줄(`record_user_request`) | 그 요청 |
| 답장 턴 | 그 턴의 `ReplyIn`·`Error` 줄마다 | 답장들의 부모(`reply_parent`). 부모가 없으면 넣지 않아요 |
| 마무리 턴 | `finish_prompt`의 `System` 줄 | 그 요청 |
| 상태 알림 턴 | `notice_prompt`가 남기는 줄 | 알림의 부모(`active`) |
| 턴 끝 | 3.1 줄, 자동 답 `ReplyOut`, 초안 `Assistant` | 그 턴의 `active` |
| 모든 턴 | 실행 중인 턴의 **첫 줄**(`push_log_with`에서, 그 줄에 `turn_req`가 따로 없을 때) | 그때의 `active` |

- 마지막 줄은 빠진 자리를 막아요. 예를 들어 하위 답을 기다리는 동안 다른 줄이 지나가지 않으면 사용자 요청 줄이 다시 쓰이지 않아, 위 표의 자리만으로는 그 턴에 `turn_req`가 없을 수 있어요. 위 표의 자리에서 넣은 값이 먼저예요(`meta.turn_req`가 있으면 그것).

- 판정은 그 턴(`turn_id`)의 항목 가운데 `turn_req`가 있는 첫 항목의 값을 써요. 없으면 접지 않아요(이전 로그 호환).
- 부모가 이미 닫힌 늦은 답장 턴도 `turn_req`는 그 닫힌 부모예요. 그 턴에서 `reply_message`로 부모에 답할 수 없으니 접힐 일이 없어요.

접지 않는 경우: 그 턴에서 다른 요청 Q에만 `reply_message`로 답했고 턴의 요청 R은 열린 채(하위를 기다림)인 경우예요. 그 마지막 글은 R에 대한 실제 내용일 수 있으니 지금처럼 카드로 보여요. 그 아래 3.1의 `답장 N개를 기다려요` 줄이 붙어 답으로 나가지 않았다는 것을 알려요.

**구현할 때 지킬 것**(design-check 대조):
- **판정 함수는 하나예요.** 앱과 백엔드가 같이 쓰는 곳(예: `src/runtime/log_fold.rs` [위치는 dev가 정함])에 순수 함수 `fold_marks(log: &[LogEntry], running_turn: Option<u64>) -> Vec<FoldMark { seq, into, kind }>`(`kind`는 `Closing`, `SameAsReply`, `Delivered`)를 둬요. 앱(3단계)은 이 함수로 접고, 백엔드(4단계)는 이 결과를 로그 응답에 실어 웹 콘솔에 줘요. 시험도 이 함수 하나에 해요.
- **실행 중인 턴은 판정하지 않아요.** `Ev::Text`는 턴이 끝나기 전에 `Assistant`로 로그에 바로 들어가요(scheduler.rs:278–298). `prepare_activity_items`와 캐시 키 `PrepKey`(activity.rs:907–917)에 `running_turn: Option<u64>`를 더하고, `turn_id == running_turn`인 항목은 접지 않아요. 턴이 끝나면 `running_turn`이 바뀌어 캐시를 다시 계산해요. 턴 끝에 새 로그를 남기지 않는 CLI(Codex·Agy)도 이 키로 접혀요.
- **두 번에 나눠 판정해요.** Claude는 `Assistant` → `System("턴 종료 · …")` → `ReplyOut`(자동 답) 순서로 로그를 써요. 시스템 줄이 `flush()`를 먼저 부르니, 한 번에 판정하면 조건 3을 볼 수 없어요. 먼저 지금처럼 항목(`Turn`, `Message`, `ReplyDelivered`)을 만들고, 그다음 짧은 후처리에서 조건 1–4를 만족하는 `Message`를 같은 턴의 답장 카드에 붙여요.
- **`chat_count`**: 지금은 `Assistant`가 `run`에 들어갈 때 더해요(activity.rs:1205). 후처리에서 마무리 글로 붙인 만큼 빼요.
- **`item_last_seq`는 `ReplyOut.seq` 그대로예요.** 마무리 글의 seq로 바꾸면 `count_cards_since`(`N new ↓`)가 같은 카드를 두 번 세요. 마무리 글이 붙은 것은 `row_key`의 `sig`에만 반영해요.
- 비교할 본문: `ReplyOut.text`의 머리(`→ {target} (req {id}): `)를 떼고 `normalize_body`로 비교해요. 지금 `ReplyDelivered` 판정과 같은 도우미를 써요.
- `ReplyDelivered`(웹 콘솔은 `delivered`) 합치기: 양쪽 `turn_id`가 모두 `Some`인데 서로 다르면 합치지 않아요(`fold_marks`의 `apart`). 한쪽이라도 `None`이면(이전 판 로그는 자동 답 `ReplyOut`이 `None`이에요) 지금처럼 내용만 보고 합쳐요. 이전 화면을 망가뜨리지 않게요.

**표시**:
- 마무리 글은 따로 카드로 그리지 않아요. 그 턴의 마지막 `ReplyOut` 카드 안 아래쪽에 흐린 한 줄 `마무리 글 보기 ▸`로 접어 둬요.
- 누르면 카드 안에서 펼쳐져요. 글은 `MUTED`, 본문 크기이고, Markdown은 지금 메시지와 같게 그려요. 펼친 상태에서는 `마무리 글 접기 ▾`예요.
- 펼침 상태는 지금의 `expanded_log_items`(답장 카드의 `ReplyOut.seq` 기준)에 넣어요. `모두 펼치기`를 누르면 지금처럼 `expanded_log_items`가 비워져 손으로 펼친 마무리 글도 접혀요. 지금의 답장 배지·오류 펼침과 같은 동작이라 그대로 둬요.
- 마무리 글이 답장 본문과 같으면(`normalize_body`가 같음) 줄조차 두지 않아요. 새 내용이 없어서요.
- 마무리 글은 대화 수(`chat_count`)에 세지 않아요.
- 그 턴에 `ReplyOut`이 둘 이상이면(여러 요청에 답함) 그 턴의 요청에 대한 `ReplyOut` 카드에 붙여요.
- `대화만 보기`와 `모두 펼치기`: `대화만 보기`에서도 접힌 채로 있어요. `모두 펼치기`는 도구 묶음만 펼치고, 마무리 글은 펼치지 않아요.
- Ctrl+F: 검색어가 마무리 글 안에 있으면 그 카드의 마무리 글을 펼친 채 보여 주고 일치를 칠해요. 검색을 닫으면 원래 접힘 상태로 돌아가요.
  - 지금 `reveal_item`은 `expanded_log_items`를 바꿔 두니 검색을 닫아도 남아요. 마무리 글은 그렇게 하지 않고, 그릴 때 `펼침 = expanded_log_items.contains(답장 seq) || (검색 중 && 마무리 글에 일치)`로 계산해요.
  - 이 값과 마무리 글 유무(마무리 글 seq)를 `row_key`의 `sig`에 넣어 높이가 다시 계산되게 해요.
  - `item_contains`에 마무리 글 텍스트를 넣어 검색 결과에 그 카드가 나오게 해요.
  - **사용자가 누른 것이 이겨요(head 결정, 요청 336).** 검색 때문에 펼쳐진 마무리 글에서 사용자가 `마무리 글 접기 ▾`를 누르면 그 글은 접히고, 검색이 이어지는 동안에도 접힌 채로 둬요. 일치 표시로 다시 펼치지 않아요. 검색을 닫았다 다시 열면(새 검색) 이 기억은 지워지고 위 규칙대로 다시 펼쳐져요 [추정: 새 검색에서 지우는 것은 design 판단]. 펼침 계산은 `펼침 = 손으로 펼침 || (검색 중 && 일치 && !검색 중 손으로 접음)`이에요.
- 그룹 피드: 구성원마다 같은 함수(`prepare_activity_items`)를 써서 같은 규칙이에요.
- 타임라인: 요청 단위라 로그 글을 그리지 않아요. 바꿀 것이 없어요.
- 읽지 않음 점, `N new ↓`: 마무리 글은 새 메시지로 세지 않아요. 읽지 않음 점(nav.rs)은 이미 `Assistant`를 세지 않아요. 단일 노드의 `N new ↓`는 위의 `item_last_seq` 규칙으로 맞아요. 그룹 피드의 `N new ↓`(activity.rs:1844)는 지금도 로그 줄 수를 그대로 세요. 이 규약 밖이고 바꾸지 않아요.
- 실행 중: 턴이 끝나기 전에는 그 `Assistant`가 마지막 글인지 모르니, 지금처럼 카드로 보여요(위 `running_turn`). 턴이 끝나 판정되면 접혀요.
- Markdown 내보내기(`export_markdown`): 접지 않고 순서대로 쓰되, 머리를 `마무리 글`로 써요(지금은 에이전트 이름).

**웹 콘솔**(remote/server.rs의 JS 렌더, 4단계):
- 판정은 브라우저에서 하지 않아요. 백엔드가 `fold_marks`로 계산해 로그 응답(`GET /api/node/{id}/log`, routes.rs:651)의 항목에 `folded_into: seq`와 `fold_kind`를 붙여요(없으면 직렬화하지 않음). `fold_kind`의 serde 이름은 `"closing"`, `"same"`, `"delivered"`예요(`FoldKind`). 계산은 노드의 메모리 로그 전체로 하고, 돌려주는 조각의 항목에만 붙여요. 저장되는 `LogEntry`에는 넣지 않아요.
  - 마무리 글(`Assistant`): `folded_into` = 붙을 답장 카드의 `ReplyOut.seq`, `fold_kind: "closing"`. 답장과 같은 내용이면 `"same"`이에요.
  - 자동 답과 겹친 `ReplyOut`: `folded_into` = 앞 `Assistant.seq`, `fold_kind: "delivered"`(앱의 `ReplyDelivered`와 같은 판정).
- 웹 콘솔은 `folded_into`만 보고 그려요.
  - `"closing"`: 그 seq의 줄 아래에 `<details><summary>마무리 글 보기</summary>…</details>`로 넣어요.
  - `"same"`: 그리지 않아요.
  - `"delivered"`: 그 seq의 줄 아래에 `답장 보냄 · req {id}` 한 줄로 그려요.
  - 줄마다 `data-seq`를 달아 뒤에 온 항목이 앞 줄을 찾을 수 있게 해요.
- 실행 중인 턴은 표시가 없어요(`running_turn`). 로그 응답에는 실행 중인 턴의 첫 seq `running_from`이 붙어요(실행 중이 아니면 없음). 콘솔은 이 값을 기억했다가, 다음 응답의 `running_from`이 달라지면(그 턴이 끝났거나 다른 턴이 시작됨) 그 seq부터 다시 받아(`?since=`) 그 줄들을 바꿔 그려요. 턴이 끝날 때 새 로그가 없어도 표시가 붙게 하려는 거예요. 지금 `log_next_seq === logNext`이면 건너뛰는 검사는 `running`이 같을 때만 건너뛰어요.
- 대상 줄이 콘솔에 없으면(백엔드 메모리 2000줄을 넘어 잘림 등) `closing`·`same`·`delivered` 줄도 보통 줄로 그려요. 붙일 곳 없이 사라지지 않게 하려는 거예요.
- 이전 백엔드는 `folded_into`도 `running_from`도 보내지 않으니 웹 콘솔은 지금처럼 다 그려요. 웹 콘솔은 백엔드가 함께 내보내니 판이 어긋날 일이 없어요.

### 5.3 상태별
- 빈 상태: 해당 없어요(답장이 있어야 생겨요).
- 대기: 실행 중에는 접지 않아요(5.2).
- 오류: 거절된 `reply_message`는 도구 실패로 접힌 턴 안에 보여요(지금의 도구 실패 표시). 턴 끝 줄(3.1)이 이유를 알려요.
- 좁은 폭: `마무리 글 보기 ▸`는 한 줄이라 줄어들지 않아요. 펼친 글은 카드 폭에 맞춰 줄을 바꿔요.
- 키보드: `마무리 글 보기`는 포커스를 받는 버튼이에요. 클릭으로 포커스를 준 뒤 Enter·Space로 펼치고 접어요. 지금 앱에는 Tab으로 칸을 옮기는 기능이 없어요. Tab 이동이 생기면 그때 이 버튼의 차례를 같이 정해요. 지금 카드 안 버튼(`copy_button` components.rs:203, 답장 배지, `error-more`)은 `track_focus`가 없어 포커스를 받지 못해요. 이 버튼은 이번 범위에서 `track_focus`와 키 처리를 넣어 받게 만들어요. 다른 카드 안 버튼은 이 규약 밖이에요. 포커스 테두리는 설정 화면의 버튼과 같아요.

## 6. 이전 판·원격

| 조합 | 동작 |
|---|---|
| 새 백엔드 (로컬·원격) | 거절 규칙과 안내문은 백엔드 일이라, 앱 판과 상관없이 적용돼요 |
| 이전 백엔드 + 새 앱 | 거절이 없고 안내문도 예전 그대로예요. 로그에 `turn_req`가 없어 마무리 글을 접지 않아요. 예전처럼 카드로 보여요 |
| 새 백엔드 + 이전 앱 | 거절과 턴 끝 줄이 보여요. 마무리 글은 예전처럼 카드로 보여요 |
| 저장된 상태 | 새 필드가 없어요. 불러올 때 `pending`을 다시 세요(2.1). 이전 판이 저장한 "자식이 열린 채 닫힌 부모"는 그대로 두고, 그 자식의 답은 지금처럼 늦은 답장이에요 |
| 이전 로그(`turn_id`나 `turn_req` 없음) | 5.2 조건 2·4로 접지 않아요. 예전처럼 카드로 보여요 |
| `for_request`·`stop_waiting`을 모르는 이전 백엔드 | 도구 스키마에 없으니 모델이 쓰지 않아요. 원격 그래프 연결로 받은 요청은 받는 그래프의 백엔드 규칙을 따라요 |

## 7. 문서 맞추기
- `SPEC.md` §3(통신 규칙): 지금 46줄(`Calling reply_message(R) closes R.`)과 55줄(`If the sender closed that parent itself by answering it...`)이 새 규칙과 맞게 다듬어야 해요. 그리고 "자식 요청이 열려 있으면 부모 요청에 답할 수 없다(`reply_message` 거절, 자동 답 없음). 출구는 cancel_request, 자식의 오류·기한, 사용자 중지." 한 문단을 더해 주세요(SPEC.md 담당). 막는 기준은 요청 단위이고, 하위 요청은 그 턴의 요청에 붙는다(`for_request`로 바꿀 수 있음)는 것도 같이요.
- `README.md`: 본문이 영어라 에이전트 소통 설명에 영어로 한 줄 더해 주세요(README 담당): `An agent answers a request only after the requests it sent for it are answered.`
- `docs/ask-user-spec.md`의 기본값 질문은 `open_children`에서 빠져요(2.1). 그 규약과 맞아요.
- `docs/ask-user-spec.md`: 막는 질문은 `pending`에 들어가니 이 규칙에 이미 맞아요. `withdraw_questions`는 2.1처럼 판정 전에 처리돼요. 고칠 것은 없어요.
- `docs/quota-routing-spec.md` 3장: `cancel_request` 거절 글에 `stop_waiting` 안내를 더했어요(3.4).

## 8. 완료 기준

자동 시험 (백엔드). 런타임 시험은 지금의 `start`·`tool_send`·`tool_reply`·`stream` 도우미로 실제 `end_turn_inner` 경로를 지나게 써요. 바꾼 안내문 문자열을 전제한 지금 시험은 새 문장에 맞춰 고쳐요:
1. 열린 자식이 있는 요청에 `tool_reply` → `Err`. 요청은 열린 채이고, 보낸 쪽에 답장이 가지 않아요. 글에 자식 id와 이름이 `id` 오름차순으로 있어요.
2. 자식이 모두 답하고 그 답장 턴에서 같은 `tool_reply` → `Ok`. 요청이 닫히고 답장이 가요.
3. 사용자 요청(`from = User`)도 1·2와 같아요.
4. `post_group`으로 만든 요청도 열린 자식으로 세어요. `notify`·fyi는 세지 않아요.
5. 자식이 오류·`[timeout]`으로 닫히면 답할 수 있어요. `cancel_request`로 거둔 뒤에도 답할 수 있어요.
6. 손자만 열려 있고 자식은 열려 있는 경우: 자식이 1번 규칙으로 답하지 못하니 부모도 거절돼요. 이전 판 상태처럼 자식은 닫혔는데 손자만 열려 있으면 부모는 답할 수 있어요(직속만 셈).
7. 저장된 `pending`이 실제 열린 자식 수와 다르면: 불러온 뒤 `pending`이 실제 수예요. `pending == 0`인데 열린 자식이 있는 상태를 직접 만들어도 `tool_reply`는 거절되고 **턴 끝 자동 답도 나가지 않아요**(같은 계산).
8. **읽지 않은 답장**: 턴이 도는 동안 자식이 답해(대기함에 `Reply`가 있음, `pending == 0`) → `tool_reply` → `Err`이고 2.1의 읽지 않은 답장 글이에요. 턴을 끝내면 답장 턴이 오고, 거기서 `tool_reply` → `Ok`.
9. 2.2의 `{state}` 네 경우가 맞게 나와요: 일하는 중, 손자를 기다림(받는 쪽이 한도에 걸려 있어도 이것), 한도(`known == true`, `clock` 형식 시각), 대기함. `known == false`면 `queued`예요. 같은 턴 두 번째 거절은 짧은 글이에요.
10. 턴 끝: 열린 자식이 있으면 자동 답이 없고(지금 시험 유지), 3.1의 로그 줄이 하나 남아요. `pending > 0`인 답장 턴이 끝날 때마다 다시 남아요. 줄에 `req_id`와 그 턴의 `turn_id`가 있어요. 자식이 4개면 `외 1개`가 붙어요. 열린 자식이 없으면 줄이 없어요.
11. 시스템 안내·요청 글·답장 턴 글(`pending` 0과 0 아님)·마무리 턴 글·도구 설명 세 개가 5.1의 문장이에요(문자열 시험).
12. 다른 요청(처리 중이 아닌 Q)에 답할 때도 Q의 열린 자식으로 판정해요.
13. **요청 단위(head 사례)**: A가 요청 1의 턴에서 B에게 하위 요청을 보내고 턴을 끝내요. 요청 2가 A에게 와요. 2의 턴에서 `tool_reply(2)` → `Ok`. 또 다른 경우로 2의 턴이 마지막 글로 끝나면 자동 답이 나가요. 1은 열린 채이고, B가 답하면 A가 깨어나 `tool_reply(1)` → `Ok`. 어느 쪽에도 늦은 답장 기록이 없어요.
14. 2의 턴에서 `for_request` 없이 보낸 요청의 부모는 2예요. `for_request: 1`로 보낸 요청의 부모는 1이고, 1의 `pending`이 늘며 2에는 영향이 없어요(`tool_reply(2)` → `Ok`).
15. `for_request`가 닫힌 요청, 남이 받은 요청, 아직 읽지 않은 요청(`started_ms` 없음), 없는 id면 `Err`이고 요청은 만들어지지 않아요. `post_group`도 같아요.
15a. **마무리 턴이 잡힌 요청에 붙이기**(2.4, 16과 엮음): A가 요청 1의 하위 요청을 요청 2의 턴에서 `stop_waiting`으로 놓아줘 1에 마무리 턴이 잡혀요(`finish_due`, 대기함에 `Request(1)`). 같은 2의 턴에서 `send_message(for_request: 1)` → 대기함의 `Request(1)`이 빠지고 `finish_due == false`예요. 2의 턴이 끝난 뒤 A의 다음 턴은 1의 본문을 다시 받지 않아요(`RequestIn(1)`이 두 번 남지 않음). 새 자식이 답하면 답장 턴에서 `tool_reply(1)` → `Ok`.
16. `stop_waiting`: B가 일하는 중인 하위 요청에 `cancel_request(id, stop_waiting: true)` → `Ok`, 놓아줌 글이에요. 부모 `pending`이 줄고 하위의 `parent`가 `GONE`이에요. B가 나중에 답하면 A 로그에 3.4의 늦은 답장 글이 남고 A는 깨어나지 않아요. 하위의 아래 요청을 다른 에이전트가 일하는 중일 때도 같아요. 질문에는 지금처럼 거절이에요.
    - 부모의 턴에서 마지막 자식을 놓아주면 마무리 턴이 잡히지 않고, 그 턴에서 `tool_reply` → `Ok`예요.
    - **다른 요청의 턴에서** 마지막 자식을 놓아주면 부모에게 마무리 턴이 잡히고(`finish_due`), 그 턴이 끝나면 마무리 턴이 와서 답이 나가요.
    - 아무도 일하지 않는 요청에 `stop_waiting` → 거두기가 되고(`Cancelled`) 결과 글이 `Cancelled. {name} won't do it.`이에요.
    - 부모가 기한(`[timeout]`)으로 닫힌 뒤 온 자식의 답은 지금 글(`원래 요청이 이미 끝나서`)이고, 3.4의 새 글은 `parent == Some(GONE)`일 때만 나와요.
17. **처음부터 끝까지**: 하위 요청 → `reply_message` 거절(2.2 글) → 턴 끝(3.1 줄) → 하위의 답 → 다시 깨움 → `reply_message` 성공. 로그에 늦은 답장 줄이 없어요.
18. 턴 끝 경로의 자동 답 `ReplyOut`과 초안에서 흘려 넣은 `Assistant`에 그 턴의 `turn_id`가 있어요(지금은 `None`, 5.2).
18a. (3단계) 5.2 표의 줄마다 `turn_req`가 들어가요: 요청 턴, 답장 턴(부모 있음·없음), 마무리 턴, 상태 알림 턴, 턴 끝 줄, 실행 중인 턴의 첫 줄. 부모 없는 답장 턴에는 표의 자리에는 없고, 첫 줄의 값만 그때의 `active`(없으면 없음)예요.

자동 시험 (화면, `fold_marks`와 `prepare_activity_items`). 로그는 가능하면 17·18·18a의 런타임 시험이 남긴 것을 그대로 넣어요:
19. 요청 R의 턴에서 `ReplyOut(t1, R)` 다음 `Assistant(t1, 다른 내용)` → 항목은 답장 카드 하나이고, 그 카드에 마무리 글이 붙어요. `chat_count`는 1 늘어요(답장만).
19a. **답장 턴**: 요청 R의 하위 답이 온 턴(`ReplyIn`, `turn_req = R`)에서 `ReplyOut(t2, R)` 다음 `Assistant(t2, 다른 내용)` → 19와 같이 접혀요. 가장 흔한 경우예요.
19b. 마무리 턴(`System`, `turn_req = R`)에서도 19와 같이 접혀요.
20. 19와 같은데 `Assistant`가 같은 내용 → 답장 카드 하나이고, 마무리 글은 붙지 않아요.
21. Claude 순서 `Assistant(t1)` → `System(턴 종료, t1)` → 같은 내용 `ReplyOut(t1)`(자동 답) → 지금처럼 `Message` + `ReplyDelivered`예요.
22. 요청 R의 턴에서 `ReplyOut(t1, Q)`만 있고 R은 열린 채 `Assistant(t1)` → 접지 않고 메시지 카드예요(5.2 조건 2).
23. `ReplyOut(t1, R)` → `Assistant(t1)` → `System(턴 종료)` → 같은 내용 `ReplyOut(t1)` → `Assistant`는 메시지 카드, 두 번째는 배지예요(조건 3).
24. `turn_id`가 `None`인 `ReplyOut`·`Assistant`는 접지 않아요(조건 4). `turn_id`는 있지만 그 턴에 `turn_req`가 없는 로그(이전 판)도 접지 않아요. 다른 턴의 `Assistant(t2)`도 카드예요. `Assistant(Some)` 다음 같은 내용 `ReplyOut(None)`(이전 판 자동 답)은 지금처럼 배지예요.
25. `running_turn == t1`이면 19의 `Assistant`는 접히지 않아요. `running_turn`이 `None`으로 바뀌면(로그 추가 없이) 다시 계산돼 접혀요.
26. 한 턴에 `ReplyOut(Q)`, `ReplyOut(R)` 다음 `Assistant` 둘 → R의 카드에 마무리 글 하나로 붙어요.
27. 검색어가 마무리 글에만 있으면 검색 결과에 그 답장 카드가 나오고 펼쳐져 그려져요. 검색을 닫으면 다시 접히고 `row_key`가 바뀌어요.
27a. 검색 때문에 펼쳐진 마무리 글에서 `접기`를 누르면 접히고, 검색어를 바꾸거나 다음 일치로 옮겨도 접힌 채예요. 검색을 닫았다 새로 열면 다시 펼쳐져요.
28. 마무리 글이 붙은 카드는 `count_cards_since`에서 한 번만 세어요.
29. Markdown 내보내기에서 마무리 글의 머리가 `마무리 글`이에요.
30. (4단계, Rust 시험) 19–24의 로그를 노드에 넣고 `GET /api/node/{id}/log`를 부르면, 항목의 `folded_into`·`fold_kind`가 `fold_marks`의 결과와 같아요. 실행 중이면 `running_from`이 그 턴의 첫 seq이고, 아니면 없어요. `since`로 두 조각으로 나눠 받아도 각 항목의 값이 같아요. 실행 중인 턴의 항목에는 표시가 없고, 턴이 끝난 뒤 다시 받으면 붙어 있어요. 이전 형태의 응답(필드 없음)도 역직렬화돼요.

사용자 확인 (화면):
31. `reply_message` 뒤에 정리 글을 쓴 턴은 답장 카드 하나와 `마무리 글 보기 ▸`로 보여요. 버튼을 눌러 포커스를 준 뒤 Enter·Space로 접고 펼 수 있어요(Tab 이동은 생기면 그때 정해요). 그룹 피드와 웹 콘솔도 같아요.
32. 하위를 기다리며 턴을 끝낸 에이전트 로그에 `req …: 답장 N개를 기다려요 …` 줄이 보이고, 마우스를 올리면 툴팁이 나와요.

## 9. 확인하지 못한 것
- 모델들이 거절 글을 받고 실제로 턴을 끝내는지, `for_request`·`stop_waiting`을 알맞게 쓰는지는 실제 실행이 필요해요(계정 사용). 짧은 두 번째 거절 글로 낭비를 줄였지만 효과는 [추정]이에요.
- 웹 콘솔과 미러의 `turn_id`: 웹 콘솔 경로(`/api/node/{id}/log`)는 `LogEntry`를 그대로 보내고, 미러의 `shrink_entry`(remote/mirror_log.rs:31)도 `turn_id`를 남겨요(qa와 design-check가 확인).
- 바꾼 안내문을 전제한 지금 시험이 몇 개인지는 `cargo test`를 돌려 봐야 알아요. 돌리지 않았어요.
- 상태 알림 묶음이 부모 둘에 걸친 턴은 `turn_req`가 첫 부모예요. 다른 부모에 `reply_message`로 답하면 접지 않아요(카드로 보임). 드문 경우라 그대로 둬요 [추정].

## 10. 구현 단계

네 단계로 나눠요. 각 단계는 뒤 단계 없이도, 이전 판 앱·백엔드와 섞여도 동작해요.

| 단계 | 범위 | 시험 | 이전 판과 섞일 때 |
|---|---|---|---|
| 1. 백엔드 규칙 | 2.1 거절(읽지 않은 답장 포함), `open_children` 하나로 통일(`tool_reply`·`can_auto`·3.1·`load_inner`), 2.2 거절 글, 3.1 턴 끝 줄, 3.4 `stop_waiting`과 `give_parent_a_turn`, 늦은 답장 글, 5.1 안내문과 도구 설명(`for_request` 문장은 빼고), 5.2 턴 끝 `turn_id` | 1–13, 16–18 | 이전 앱은 새 시스템 줄을 그냥 시스템 줄로 보여요. 이전 백엔드 상대의 원격은 바뀌는 것이 없어요 |
| 2. `for_request` | 2.4 인자, 조건, 마무리 항목 빼기, 안내문 한 줄, 도구 설명, `tool_brief` | 14, 15, 15a | 인자를 모르는 이전 백엔드는 스키마에 없어 모델이 쓰지 않아요 |
| 3. 앱 접기 | `LogEntry.turn_req`(백엔드), `fold_marks`, 활동 로그·그룹 피드 접기, `running_turn`, 검색, 키보드, 내보내기, `ReplyDelivered`의 `turn_id` 조건 | 18a, 19–29, 31 | `turn_req`가 없는 로그(이전 백엔드)는 접지 않아요. 1단계 없이 들어가도 안전해요: 턴 끝 항목의 `turn_id`가 `None`이면 접지 않을 뿐이에요(초안에서 흘려 넣은 마무리 글은 1단계 뒤에 접혀요) |
| 4. 웹 콘솔 | 로그 응답의 `folded_into`·`fold_kind`, 웹 콘솔 그리기와 턴 끝 다시 받기 | 30 | 필드가 없으면 웹 콘솔은 지금처럼 다 그려요 |

사용자 확인 32는 1단계 뒤, 31은 3단계 뒤(웹 콘솔 부분은 4단계 뒤)에 해요.

