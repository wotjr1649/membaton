# 0001 MemBaton PoC: M0 호스트 계약 스파이크 결과

- 날짜: 2026-12-04. 환경: Windows 11 Pro 26200, Codex CLI 0.173.0, Claude Code 2.1.336.
- 질문 목록: [plan.md](plan.md#m0-호스트-계약-스파이크)의 Q1~Q10. 해석과 설계 반영은 [review.md](review.md).
- 상태: Codex 쪽(Q1~Q7, Q9)은 끝났다. Claude 쪽(Q8, Q9)은 모델 응답이 필요한 항목이 사용자 실행을 기다린다.

## 도구

| 파일 | 역할 |
| --- | --- |
| `spikes/m0/server.py` | 표준 라이브러리만 쓴 Streamable HTTP MCP 서버. 요청을 JSONL로 기록한다. Authorization 값은 기록하지 않고 종류(ok, missing, empty, placeholder, other)만 남긴다. `crash` 도구, `MBSPIKE_STATEFUL=1` 세션 모드, `/hook/prompt`·`/hook/stop` http 훅 경로가 있다 |
| `spikes/m0/한글 경로/probe.py` | 훅으로 실행되어 부모 프로세스, argv, stdin을 기록하고 한글 코드워드를 UTF-8로 출력한다 |
| `spikes/m0/spawn_probe.py`, `heartbeat.py` | 훅 프로세스의 작업 객체(job object) 소속과 제한 플래그를 기록하고, breakaway로 하트비트 프로세스를 분리 실행한다 |
| `spikes/m0/loop.py` | 서버를 3초 간격으로 다시 띄워 데몬 재시작을 흉내 낸다 |
| `spikes/m0/claude-check.ps1` | Claude 쪽 점검. 사용자가 일반 터미널에서 실행한다 |

Codex 공통 실행 형태:

```
codex exec --ignore-user-config --dangerously-bypass-hook-trust --skip-git-repo-check --ephemeral --json \
  -s read-only -C <임시 폴더> -c model_reasoning_effort="low" \
  -c mcp_servers.mbspike.url="http://127.0.0.1:47899/mcp" \
  -c mcp_servers.mbspike.bearer_token_env_var="MBSPIKE_TOKEN" \
  -c mcp_servers.mbspike.default_tools_approval_mode="approve" \
  -c 'hooks.SessionStart=[{hooks=[...]}]' ...  "<프롬프트>"
```

첫 실행(A)에서 `MBM0-...` 표식을 그대로 물었더니 모델이 개발자 컨텍스트를 비공개로 보고 답하지 않았다. 이후 "테스트 기록(비밀 아님)의 코드워드" 형식으로 바꿨다.

## Codex 0.173.0 결과

| Q | 답 | 근거 |
| --- | --- | --- |
| Q1 | 서버가 6초 늦게 떠도 시작 중 재시도로 붙는다. 서버가 죽었다 다시 뜨면 무상태 서버는 그대로 이어지고, 세션 ID를 쓰는 서버가 404를 주면 Codex가 다시 `initialize`해 같은 호출을 성공시킨다. 서버가 없으면 MCP 도구 없이 시작한다(17초). 이때 `mcp_tool` 훅이 있으면 세션이 136초로 늘어난다 | 실행 E, F1, F2, D2, D |
| Q2 | 예. `mcp_tool` 훅이 돌려준 `hookSpecificOutput.additionalContext`가 SessionStart와 UserPromptSubmit 모두에서 모델에 들어간다. command 훅의 표준출력 평문도 들어간다 | 실행 B: 모델이 세 경로의 코드워드를 모두 답함 |
| Q3 | `commandWindows`는 `pwsh.exe`(PowerShell 7)로 실행된다. cmd.exe가 아니다. 맨 앞 `&`가 있어도 없어도 동작하고, 공백과 한글이 든 경로 인수도 된다 | probe H1·H2·H3의 부모 프로세스 |
| Q4 | 한글이 깨지지 않는다. command 표준출력(UTF-8 바이트), `mcp_tool` JSON, MCP 도구 결과 모두 그대로 왔다 | 실행 B |
| Q5 | 모델이 부른 `tools/call`의 `_meta`에 `sessionId`, `threadId`, `x-codex-turn-metadata`(session_id, turn_id, model, sandbox_mode 등)가 있다. 훅이 부른 호출에는 `_meta.threadId`만 있다. HTTP 헤더에는 세션 ID가 없다(User-Agent `codex-mcp-client/0.173.0`, `mcp-protocol-version: 2025-06-18`). `initialize`의 clientInfo는 `codex-mcp-client` | 실행 B 요청 기록 |
| Q6 | 아니다. `disabled_tools`에 넣은 도구는 모델 목록에서 빠지지만, 같은 도구를 부르는 `mcp_tool` 훅도 서버에 닿지 않는다(오류 없이 건너뜀). 훅 전용 도구는 모델에게도 보여야만 쓸 수 있다 | 실행 C: `tools/call` 0건 |
| Q7 | 예. Stop `mcp_tool`이 `{"decision":"block","reason":...}`을 돌려주면 이유 문장이 새 입력처럼 들어가 한 번 더 진행한다. 두 번째 Stop 호출의 `stop_hook_active`는 JSON 불리언 `true` | 실행 A, B |
| Q9 | 훅 프로세스는 Codex가 만든 작업 객체 안에 있다. 제한 플래그 0x2800은 BREAKAWAY_OK와 KILL_ON_JOB_CLOSE다. `CREATE_BREAKAWAY_FROM_JOB` 분리는 성공했고 Codex가 끝난 뒤에도 하트비트가 갱신됐다. breakaway 없이 띄우면 그 Codex가 끝날 때 함께 죽는다 | 실행 H(jobrun 밖에서 실행) |
| Q10 | 47821은 비어 있고 제외 범위(50000~50059) 밖이다 | 이전 확인 |

훅 입력(stdin) 필드:

- SessionStart: `session_id, transcript_path, cwd, hook_event_name, model, permission_mode, source`
- UserPromptSubmit: 위 필드에 `turn_id, prompt`가 더해지고 `source`는 없다
- `mcp_tool` 훅의 `input` 템플릿 `${session_id}`, `${cwd}`, `${turn_id}`, `${stop_hook_active}`는 모두 실제 값으로 바뀌었다

## Claude Code 2.1.336 부분 결과

`claude-check.ps1`의 구문을 검사하려던 `pwsh -Command` 호출이 파일 경로를 명령으로 이어 붙여, 이 작업 세션의 Bash에서 스크립트가 실제로 실행됐다(2026-12-04 11:41 KST). Claude는 "Failed to authenticate: OAuth session expired and could not be refreshed"로 모델을 부르지 않고 끝났다(API 시간 0, 토큰 0, `--no-session-persistence`). 훅과 MCP 연결은 모델 호출 전에 일어나 기록됐다. 남은 프로세스는 없었고, `--setting-sources project`와 `--strict-mcp-config` 덕분에 사용자 설정·플러그인을 불러오지 않아 claude-mem 기록도 생기지 않았다.

- MCP: 먼저 `server/discover`(프로토콜 2026-07-28, `_meta`에 clientInfo)를 보내고, 스파이크 서버가 -32601을 돌려주자 `initialize`(2025-11-25)로 내려갔다. 두 호스트가 서로 다른 프로토콜 시대로 접속한다.
- 문자열 command 훅은 Git Bash(`bash.exe`)로 실행된다. exec 형식(`command` + `args`)은 셸 없이 `claude.exe`가 직접 실행하며, 공백·한글 경로가 된다.
- 훅 입력: SessionStart `session_id, transcript_path, cwd, hook_event_name, source`. UserPromptSubmit은 여기에 `prompt_id, permission_mode, prompt`가 더해진다.
- http 훅은 `allowedEnvVars`로 헤더의 토큰을 확장해 보냈다(User-Agent `axios/1.15.2`).
- 토큰 환경변수가 없을 때: MCP는 `${MBSPIKE_TOKEN}`를 글자 그대로 보냈고(401, 디버그 로그에 "Missing environment variables" 경고만), http 훅은 빈 Bearer를 보냈다(401, 조용히 실패).
- Q9(부분): 훅 프로세스는 제한 0x1800(BREAKAWAY_OK, SILENT_BREAKAWAY_OK, KILL_ON_JOB_CLOSE 없음)인 작업 안에 있었고, breakaway 분리와 종료 뒤 생존이 확인됐다. 이 claude는 같은 0x1800 작업에 든 이 세션의 Bash에서 떴으므로 일반 터미널 결과가 필요하다.

### 사용자 실행 대기

일반 pwsh 7 터미널에서 `pwsh -File spikes/m0/claude-check.ps1`을 실행하고, 마지막에 나오는 결과 폴더 경로를 알려 주면 된다. sonnet으로 짧은 호출 3번을 한다. Claude 설정 파일은 바꾸지 않는다.

확인할 것: 주입(command 표준출력, http `additionalContext`, 한글)이 모델에 보이는가, Stop http 훅의 block이 한 번 더 진행시키는가, 모델이 부른 `tools/call`에 세션 ID(`_meta`나 헤더)가 있는가, 서버 재시작 뒤 다시 붙는가, 일반 터미널에서 Q9, 토큰이 없을 때 모델이 받는 오류.

## 함께 드러난 사실

1. Codex 0.173은 기본값에서 MCP 도구 호출에 승인을 요구한다. `approval_policy="never"`이면 "MCP tool call requires approval, but approval policy is never"로 실패했다(실행 A). 서버별 `default_tools_approval_mode="approve"`로 풀렸다. `mcp_tool` 훅 호출에는 승인이 필요 없었다.
2. `--ignore-user-config`는 사용자 훅을 끄지 않는다. 이번 Codex 시험 9번이 사용자의 claude-mem DB에 임시 폴더 cwd로 `sdk_sessions` 9건, `session_summaries` 7건을 남겼다. `-c features.hooks=false`를 더하면 인라인 훅과 사용자 훅이 모두 꺼졌다(claude-mem 기록 증가 0, 프로브 미실행).
3. 서버가 없을 때 `mcp_tool` 훅 3개가 세션을 17초에서 136초로 늘렸다(실행 D와 D2). 훅 하나에 약 40초로 추정하며, 훅별로 따로 재지는 않았다.
4. 간단한 프롬프트 한 번에도 Codex의 input_tokens는 3만5천~4만(캐시 포함)이었다(실행 C, D). 사용자 훅·스킬 주입이 포함된 값이다.

## 정리

- 스파이크 서버는 실행마다 jobrun으로 띄우고 멈췄다. 하트비트는 60초 뒤 스스로 끝나며, 확인 시점에 남은 프로세스는 없었다.
- 임시 폴더(`mbm0out.*`, `mbm0work.*`, `mbm0claude.*`, 자체 시험 폴더)는 이 문서에 증거를 옮긴 뒤 지웠다.
- claude-mem DB의 시험 기록(위 2번)은 다른 도구의 DB이므로 지우지 않았다. 지우려면 claude-mem 자체 기능으로 처리한다.
