# 0001 MemBaton PoC: 조사 근거

2026-12-04에 서브에이전트 5개와 직접 확인으로 수집했다. 외부 사실은 출처와 날짜를 함께 적는다. 이 문서는 의사결정의 근거이며 계약은 [spec.md](spec.md)가 정한다.

## 1. 원래 대화 보존본의 한계

- `docs/shared-chat`의 도구 출력 94개는 모두 `redacted` 상태다. 원래 대화의 외부 사실 주장은 보존본으로 감사할 수 없어서 아래처럼 다시 확인했다.
- 원래 대화의 M139에서 보존 기간을 물었으나 답이 없었다. 2026-12-04 사용자 결정 D1로 정했다.

## 2. 버전과 호스트 계약 (2026-12-04 확인)

| 대상 | 확인 내용 | 출처 |
| --- | --- | --- |
| Claude Code | latest 2.1.336, stable 태그 2.1.332 | npm `@anthropic-ai/claude-code` |
| Codex CLI | 0.173.0 (2026-12-02) | github.com/openai/codex releases |
| Codex 문서 | `developers.openai.com/codex/*`가 `learn.chatgpt.com/docs/*`로 308 이동 | learn.chatgpt.com/docs/hooks |
| rmcp | 3.12.1 (2026-12-02). stdio와 Streamable HTTP 서버. 3.5→3.12 사이 10회 릴리스 | crates.io, github.com/modelcontextprotocol/rust-sdk |
| rusqlite | 0.43.0, `bundled`는 SQLite 3.54.1이고 FTS5 포함 | crates.io, libsqlite3-sys build.rs |
| SQLite WAL | 3.7.0~3.51.2의 동시 쓰기·체크포인트 손상 버그가 3.51.3에서 수정됨 | sqlite.org/wal.html |
| Lindera | 7.3.0. ko-dic 임베드 시 바이너리 약 80MB 증가(디버그·Linux 측정), 빌드 시 사전 다운로드, Rust 1.89 이상 | crates.io, lindera-tantivy issue #116 |
| MCP 명세 2026-07-28 | Streamable HTTP는 `Origin` 검증 필수, 127.0.0.1 바인딩과 인증 권장 | modelcontextprotocol.io/specification/latest |

### Claude Code (code.claude.com/docs/en/hooks, /mcp)

- 훅 처리기 종류: `command`, `http`, `mcp_tool`, `prompt`, `agent`
- SessionStart는 `command`와 `mcp_tool`만 지원한다. 실행 시점에는 MCP가 준비되지 않아 `mcp_tool`이 건너뛰어질 수 있다.
- `additionalContext`는 문자열당 10,000자 상한이다.
- exec 형식(`command`+`args`)은 셸 없이 실행되어 공백·한글 경로에 안전하다.
- 원격 HTTP MCP 연결
  - 첫 연결이 일시 오류로 실패하면 재시도한다.
  - 중간에 끊기면 지수 백오프로 5회 재연결하고, 이후 최대 약 하루까지 재시도한다.
  - discovery cache(`MCP_DISCOVERY_CACHE=1`)를 켜면 첫 도구 호출 때 연결한다.
- `mcp_tool` 훅의 결과 텍스트는 command 훅의 stdout과 같은 규칙으로 해석된다.

### Codex (learn.chatgpt.com/docs/hooks, /docs/extend/mcp)

- 훅은 기본 활성이고 처리기는 `command`와 `mcp_tool`이다.
- 사용자 관리 훅은 `/hooks`에서 신뢰 승인이 필요하다. 정의가 바뀌면 다시 승인해야 한다.
- SessionStart·UserPromptSubmit의 `additionalContext` 기본 상한은 2,500토큰이다(`additionalContextLimit`으로 조정).
- `mcp_tool` 훅은 이미 연결된 MCP 서버의 도구를 `${field}` 템플릿 인자로 호출한다.
- HTTP MCP는 `url`, `bearer_token_env_var`, `required`, `startup_readiness`를 지원한다. stdio 서버는 도구 목록이 캐시돼 있으면 첫 사용 때 시작할 수 있다.
- `notify`는 legacy다. Codex 자체 Memories 기능(`features.memories`)이 있다. 이 PC에서는 꺼져 있다.
- Windows 훅 실행 셸: 서브에이전트는 `%COMSPEC% /C`라고 보고했다. 그러나 이 PC의 claude-mem 훅 정의는 `commandWindows`에 PowerShell 호출 연산자 `&`를 쓴다. M0 Q3에서 확인한다.

## 3. 다른 메모리 도구의 연결 구조

소스에서 확인했다(2026-12-04, GitHub).

| 도구 | 구조 |
| --- | --- |
| claude-mem 17.2.1 | 세션마다 `node mcp-server.cjs` stdio 중계 + 사용자당 Bun worker(Express HTTP, 포트 `37700+uid%100`). 훅마다 `claude-mem.exe hook ...` 실행 |
| Engram 3.7.2 (Go) | 세션마다 `engram mcp` + 훅이 `engram run -d`로 띄우는 데몬. `LockFileEx` 시작 잠금, pidfile token 검증, `CREATE_BREAKAWAY_FROM_JOB` 후 거부되면 재시도 (`cmd/engram/run_detach_windows.go`) |
| AgentMemory 0.9.34 | 세션마다 `node plugin-bridge.mjs` + iii 엔진 데몬(ELv2) |
| MCP Memory Service 13.2.1 | 세션마다 `uvx memory server` + SessionStart 훅이 HTTP 서버를 분리 실행(`ensure-server.js`) |

네 도구 모두 세션마다 중계 프로세스를 띄운다. 두 호스트가 HTTP MCP 직접 연결과 `mcp_tool`·`http` 훅을 지원하므로 MemBaton은 세션당 프로세스 0개로 설계한다(D5).

조건 6개(두 호스트 공유, 실제 만료, 기간 요약, 한국어, ChromaDB 없음, Windows 단일 실행 파일)를 모두 갖춘 기존 도구는 찾지 못했다. 가장 가까운 Engram도 만료가 없고(`review_after`는 재검토 표시) trigram이라 2음절 한국어를 찾지 못한다.

## 4. claude-mem 실사용 측정

2026-12-04, 이 PC에서 읽기 전용으로 측정했다. 최근 14일 Claude 대화 기록 511개와 Codex 기록 121개, `~/.claude-mem/claude-mem.db`를 읽었다. 토큰은 한글 1글자를 1토큰, 그 밖의 문자 3.5글자를 1토큰으로 어림한 추정치다.

| 항목 | 값 |
| --- | --- |
| 상주 프로세스 | stdio `mcp-server` 21개 1,354.6MB, worker 5개 291MB |
| 저장량 | DB 7.2GB, 폴더 11GB. 8월 4일 이후 observation 242,435개, 최근 30일 84,988개. 프로젝트 125개 |
| 최근 30일 세션 | Claude 1,323, Codex 1,438 |
| SessionStart 주입 | Claude p50 약 340토큰(최대 626), Codex p50 약 350~375토큰. 훅 지연 p50 0.81초, p90 3.1초 |
| PreToolUse file-context | 7,202회, 출력은 거의 없음, 실행마다 p50 213ms |
| MCP 검색 | 511세션 중 73회, 결과 p50 약 900토큰 |
| 스킬 설명 | 스킬 31개, Codex 세션마다 약 2,775토큰 |
| 요약 길이(30일 7,686개) | 전체 p50 720자, p90 1,471자. request 59/114, learned 166/356, completed 165/361, next_steps 120/259자. 본문 한글 비율 56% |
| 사용자 설정 | `CONTEXT_OBSERVATIONS=10`(기본 50), `SESSION_COUNT=3`(기본 10), `SHOW_LAST_SUMMARY=false`, `SEMANTIC_INJECT=false`, `PROVIDER=codex` |

측정 방법: Claude 기록의 `attachment.hookEvent`·`stdout`·`durationMs`, Codex 기록의 developer 메시지, DB의 `observations`·`session_summaries`를 집계했다. M6에서 같은 방법으로 MemBaton과 비교한다.

## 5. 저장소·한국어 검색

- FTS5 `unicode61`은 한글 어절을 한 토큰으로 본다. `인증`으로 `인증에서`를 찾지 못한다(로컬 실험, SQLite 3.50.4).
- `trigram`은 3글자 미만 질의가 0건이라 2음절 단어(`오류`, `인증`)를 찾지 못한다.
- rusqlite에는 FTS5 사용자 토크나이저 API가 없다. 그래서 Rust에서 미리 분해한 토큰을 일반 FTS5 열에 저장한다.
- 25개 평가 질의 초안: 조사·활용형, 한영 혼합, 식별자, 경로, NFC/NFD, 1~2음절, 결과가 없어야 하는 질의. M5에서 `eval/korean-queries.json`으로 만든다.

## 6. Claude·Codex 사용 방식

2026-12-04 조사. 근거는 조사자 I1의 보고(설치된 claude-mem 번들 코드, 공식 문서)와 [M0 결과](m0-spike.md)다. OpenRouter는 쓰지 않는다(D18).

### 6.1 호스트로 연결하는 방식

| 항목 | Claude Code 2.1.336 | Codex 0.173.0 |
| --- | --- | --- |
| MCP 접속 | `type: "http"`. 2026-07-28 `server/discover`를 먼저 보내고 안 되면 `initialize` 2025-11-25 | `initialize` 2025-06-18. 404면 다시 초기화 |
| 세션 식별 | 확인 대기(Q8) | 모델 호출의 `_meta.sessionId`, `x-codex-turn-metadata` |
| 훅 실행 | 문자열 command는 Git Bash, exec 형식(`command` + `args`)은 직접 실행 | `commandWindows`는 pwsh |
| 권장 훅 | exec 형식 `membaton.exe hook claude <event>` | `membaton.exe hook codex <event>` |
| 도구 승인 | `permissions.allow`에 `mcp__membaton__*` | `approval_policy="never"`이면 `default_tools_approval_mode="approve"`가 있어야 도구가 동작 |
| 토큰 | 환경변수가 없으면 `${VAR}` 글자를 보냄. 파일을 읽는 헤더 도우미나 훅이 안전 | `bearer_token_env_var` 또는 헤더 도우미 |

### 6.2 claude-mem이 LLM을 쓰는 방식

- Codex: `codex exec`가 아니라 `codex app-server --listen stdio://`와 JSON-RPC로 통신한다. 임시 `codex-home`에 `auth.json`을 링크(Windows는 복사)하고, `thread/start`에 `ephemeral:true`, `sandbox:"read-only"`, 빈 기본 지시를 준다. 기능 약 30개와 상속 MCP를 끄고 응답으로 잠금을 검증한다. 출력은 `outputSchema`. 동시 2개, 묶음 8건, 32,000자, 추론 low. ChatGPT 로그인만 받는다.
- Claude: Agent SDK `query()`로 Claude Code 바이너리를 띄운다. `tools:[]`, `settingSources:[]`, `strictMcpConfig`, 빈 MCP, 모델 haiku.
- 비용의 원인: 도구 호출마다 관찰을 만들어 요약한다. 이 PC 최근 14일 관찰 30,538건, 요약 1,921건이며 모두 Codex 백엔드였다. 하루 75~4,612건이었다.
- 설치 경로: 훅은 `%LOCALAPPDATA%/claude-mem/bin/claude-mem.exe`를 쓴다. 플러그인 캐시에는 15.18.4와 16.1.5 번들이 있다(2절의 17.2.1과 다르며, 어느 쪽이 도는지는 확인하지 않았다).

### 6.3 MemBaton 제안

1. 기본값은 LLM 호출 없음(`llm.backend = "none"`). 체크포인트는 일하는 호스트가 Stop 유도로 쓰고(D11), 기간 요약은 체크포인트를 시간순으로 묶어 결정적으로 만든다. 비밀 판별에도 LLM을 쓰지 않는다. 텍스트를 모델에 보내는 것 자체가 유출이다.
2. 쓸 만한 곳은 모두 수동이고 선택이다.

| 용도 | 백엔드 | 실행 | 상한 | 실패 시 |
| --- | --- | --- | --- | --- |
| 만료가 가까운 결정 정리 제안(`membaton consolidate`) | Codex | 사용자가 직접 | 1회 입력 8,000자, 하루 3회 | 아무것도 바꾸지 않음. 쓰기는 사용자 확인 뒤 |
| 검색 평가 판정(M5·M6) | Codex, 추론 low | 개발 중 스크립트 | 100회 미만 | 그 지표를 건너뜀 |
| 한영 별칭 초안 | Codex | 개발 중 1회 | 몇 회 | 제품 경로에 넣지 않음 |

3. 백엔드는 Codex를 먼저 둔다. 저장된 로그인을 그대로 쓰고, `--ephemeral`, 읽기 전용 샌드박스, `--output-schema`가 있다. Claude는 이 환경에서 셸 자식 프로세스가 OAuth 토큰을 받지 못해 실패했고(M0), 장기 토큰(`claude setup-token`)을 저장하는 것은 사용자가 정할 일이므로 기본 후보에서 뺀다.
4. Codex 호출 형태:

```
codex exec --ephemeral --ignore-user-config -c features.hooks=false -s read-only \
  --skip-git-repo-check --output-schema <스키마 파일> --json -C <빈 임시 폴더>   (프롬프트는 stdin)
```

   - `--ignore-user-config`만으로는 사용자 훅이 돌아 claude-mem이 호출을 기록했다. `-c features.hooks=false`를 더하면 꺼졌다(M0). 플러그인·스킬 주입이 남는지는 확인하지 않았다.
   - 120~180초 제한, 파일 잠금으로 한 번에 하나, 입력은 기억 텍스트만(대화 원문·도구 출력 금지), 보내기 전에 비밀 가리기, 결과는 `trust=agent` 데이터로 취급한다.
   - 간단한 프롬프트 한 번에도 input_tokens가 3만5천~4만이었다(M0). 하루 상한을 두는 이유다.
5. 넣지 않는 것: 훅·데몬 요청 경로 안의 LLM 호출, `codex app-server`(실험 단계), OpenRouter, API 키 기본값.

### 6.4 약관과 남은 위험

- Anthropic: Pro·Max 사용 한도는 개인의 일반적인 Claude Code·Agent SDK 사용을 전제한다. 자기 계정으로 수정하지 않은 바이너리를 쓰는 것은 금지되지 않았지만 명시적으로 허용된 것도 아니다(법적 판단은 미확인).
- OpenAI: 공식 문서가 `codex exec`를 요금제 지원 경로로 안내한다. 약관의 "프로그램 방식 추출 금지"가 로컬 자동화에 적용되는지는 미확인이다.
- 사용 한도는 사용자 본인의 세션과 공유한다. 기본값 끔과 수동 실행, 하루 상한으로 묶는다.
- 출처: https://code.claude.com/docs/en/headless , https://code.claude.com/docs/en/legal-and-compliance , https://learn.chatgpt.com/docs/non-interactive-mode , https://learn.chatgpt.com/docs/auth , https://openai.com/policies/row-terms-of-use/
