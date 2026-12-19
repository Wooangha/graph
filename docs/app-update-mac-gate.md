# Mac에서 앱 업데이트 관문 확인하기

앱 안에서 업데이트하기(`docs/app-update-spec.md` 4.3)를 만들기 전에, 실제 Mac에서 "실행 중인 앱이 자기 자신을 바꿀 수 있는지"를 확인해요. 작은 시험 앱 `WoviGateTest.app`을 응용 프로그램 폴더에 만들어 Wovi가 할 일을 똑같이 해 봐요. 진짜 `Wovi.app`이나 다른 앱은 건드리지 않아요. Xcode나 Rust는 필요 없어요.

준비: macOS 13 이상, 터미널. 5분쯤 걸려요.

## 1. 스크립트 받기

저장소를 받아 둔 Mac이면 그 폴더에서 바로 3으로 가요. 아니면 터미널에서:

```sh
cd ~/Downloads
curl -fsSLO https://raw.githubusercontent.com/Wooangha/graph/main/packaging/macos/update-gate.sh
```

## 2. 시험 1: 그냥 해 보기

```sh
bash update-gate.sh run
```

- 시험 앱이 열리고 몇 초 안에 스스로 이름을 바꾸고 새 복사본을 켜요. 창은 뜨지 않아요.
- **화면에 뜨는 것을 봐 두세요.** "앱 관리" 허락 창, "WoviGateTest이(가) 앱을 수정하지 못하도록 차단되었습니다" 같은 알림, "그래도 열기"를 묻는 창 등. 허락 창이 뜨면 **아직 허락하지 말고** 닫거나 "허용 안 함"을 눌러 주세요.
- 끝나면 `===== Wovi 업데이트 관문 결과 =====` 블록이 나와요. 통째로 복사해 두세요.

## 3. 시험 2: 앱 관리를 허락하고 다시 하기

시험 1에서 `2-rename-self-to-old: rc=1`이나 `Operation not permitted`가 보였을 때만 해요.

1. 시스템 설정 → 개인정보 보호 및 보안 → **앱 관리**를 열어요.
2. 목록에 `WoviGateTest`가 있으면 켜요. 없으면 `+`를 눌러 응용 프로그램 폴더의 `WoviGateTest.app`을 더하고 켜요.
3. 다시 돌려요:

```sh
bash update-gate.sh run
```

결과 블록을 다시 복사해 두세요.

## 4. (넣어도 되고 빼도 됨) 격리 실행 확인

다운로드 폴더에서 연 앱이 격리 실행(App Translocation)되는지 봐요. macOS가 "열 수 없음"으로 막으면 그대로 닫고 결과에 "막힘"이라고 적어 주세요.

```sh
bash update-gate.sh transloc
```

## 5. 정리

```sh
bash update-gate.sh clean
```

시험 앱과 시험이 만든 파일만 지워요. "지우지 못했어요"가 나오면 Finder에서 응용 프로그램 폴더를 열고 `WoviGateTest.app`(숨은 `.WoviGateTest.app.old-1`도, Cmd+Shift+. 로 보임)을 휴지통으로 옮겨 주세요. 앱 관리 목록의 `WoviGateTest`도 꺼도 돼요.

## 6. 보내 줄 것

아래 양식을 채우고, 2·3·4에서 복사한 결과 블록을 함께 붙여 주세요.

```text
macOS 버전과 칩:            (예: 15.2, Apple Silicon / Intel)
Wovi를 둔 곳:               (예: /Applications)
계정 종류:                  (관리자 / 표준 사용자)

관문 1. 실행 중인 앱이 자기 이름을 바꿀 수 있었나요?
  시험 1 결과:              (됨 / 안 됨)
  허락 창이나 알림이 떴나요? (안 뜸 / 떴음: 문구를 적어 주세요)

관문 2. 새 복사본이 경고 없이 켜졌나요? (new-copy-seen-within-20s)
  결과:                     (yes / no)
  "그래도 열기"나 다른 경고: (없음 / 있음: 문구)

관문 3. 앱 관리를 허락한 뒤에는 됐나요? (시험 2, 했을 때만)
  결과:                     (됨 / 안 됨 / 안 해 봄)
  앱 관리 목록에 WoviGateTest가 저절로 있었나요? (있었음 / 직접 더함)

(넣으면) 격리 실행:          (translocated=yes / no / 막힘)
정리:                       (다 지워짐 / 손으로 지움)

결과 블록:
(여기에 붙여 넣기)
```
