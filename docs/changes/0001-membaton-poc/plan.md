# 0001 MemBaton PoC: 계획

- 상태: 후보(candidate), 개정 6판(2026-12-04). [명세](spec.md) 6판에 맞췄다. 감사 지적 V01~V29, W01~W20, X01~X16, Y01~Y16, Z01~Z12와 재결정 U1~U6을 반영했다([review.md](review.md) 1·6·7·8절). 6판 재감사(세 번째 주기 2회차)는 HOLD다([review.md](review.md) 8.2절). 새 감사 주기가 승인되기 전에는 명세를 고치거나 구현하지 않는다. 단계 번호 M0~M6은 MemBaton 구현 단계이며 devflow 실행 모드와 관계없다.
- 근거: [의도](intent.md), [명세](spec.md), [조사 근거](research.md), [M0 결과](m0-spike.md)

## 순서

| 단계 | 내용 | 완료 기준 |
| --- | --- | --- |
| M0 | 호스트 계약 스파이크 | Codex 쪽 끝남. Claude 쪽 Q8·Q9는 사용자가 `spikes/m0/claude-check.ps1`을 실행한 결과로 마무리 |
| M0b | 남은 호스트 계약 | 아래 표 B1~B6에 증거가 있는 답. 가정과 다르면 spec 2·3·4절을 고친 뒤 M2 시작 |
| M1 | 코어 라이브러리: 스키마, 범위 식별, 수명 규칙, 설정, 정화·가리기, bigram 검색, 주입 조립 | 아래 "M1 시험" 전부 통과 |
| M2 | 데몬: rmcp 무상태 HTTP MCP, 인증, Origin·Host 검사, `SO_EXCLUSIVEADDRUSE`, 단일 실행, `/health` HMAC 증명, `/hook/*`, 세션 결속 | HTTP JSON-RPC 통합 시험. 두 프로토콜 시대(`server/discover` 2026-07-28, `initialize` 2025-11-25·2025-06-18) 계약 시험. rmcp 설정(`with_legacy_session_mode(false)`, `with_json_response(true)`, `stateless_protocol_metadata_required=false`) 확인. 잘못된 토큰·Origin·Host 거절. 두 번째 데몬 거절. 등록되지 않은 Codex `_meta.sessionId`, 헤더 없는 Claude 요청, 다른 프로젝트 id·`source_ids` 거절. 도구 스키마에 범위 인자가 없음. 훅 `cwd`가 다른 저장소로 바뀌어도 세션 범위가 그대로임(X01). 토큰을 모르는 가짜 리스너에 훅·도우미·CLI가 토큰을 보내지 않음(X04). `/mcp`는 파생 자격만, `/hook`·`/admin`은 원 토큰만 받음. 만료된 파생 자격은 401(Y05). Claude 프로세스 키가 맞지 않거나 그 프로세스가 끝났으면 거절(Y04), 가장 가까운 조상 우선과 `hook_seq` 최대 세션 선택(Z09). Claude 파생 자격 1시간, 최대 수명보다 먼 `exp_ms` 거절(Z10). `MEMBATON_TEST_HOME`이 있으면 `ensure`가 `--home`을 넘기고, 시험 설정에 `daemon.port`가 없으면 시작 거절(Z02). 데몬 실행 중에는 `ensure`가 토큰을 새로 만들지 않음(Z11). 데몬 재시작 뒤 같은 연결로 호출 성공. 훅 프로세스 지연 p50·p95 기록 |
| M3 | 동시성과 장애 | `MEMBATON_TEST_HOME` 시험 폴더와 자유 포트에서(Z02), 시험 설정의 상한(`limits.*`)을 올린 뒤(X11) 동시 클라이언트 20개가 각각 200번 쓰기, 중복 `event_id` 재전송, 같은 topic 경합 → 행 수·revision·충돌 정확. 쓰는 중 `taskkill /F` 뒤 `integrity_check` 통과 |
| M4 | 호스트 연동: Claude 로컬 플러그인(`setup claude`), Codex 훅·MCP(`setup codex --print`), `mcp-headers`, `ensure`(breakaway), `autostart`, 기동 실패 알림, `uninstall --print`, `doctor`. 설치 경로에 공백·`'`·`$`·`%`·`&`가 있을 때 셸별 형식 또는 거절 안내(Z08) | 실제 두 호스트에서 양방향 인계 기록. 열린 Codex 세션이 다음 프롬프트에서 Claude 변경을 받음. Codex 훅으로 띄운 데몬이 그 Codex 종료 뒤에도 삶. 관문: 사람이 수동 인계 3회를 해 보고 계속할지 정함 (V13) |
| M5 | 수명·forget·purge·가리기, 한국어 평가 | 아래 "M5 시험" 전부 통과 |
| M6 | 실사용 측정 | 검증 프로젝트에서 3~7일 사용. 아래 "M6 지표" 기록 |

## M0 호스트 계약 스파이크

상태: Codex 쪽 끝남, Claude 쪽 사용자 실행 대기. 결과는 [m0-spike.md](m0-spike.md).

목적: 설계가 기대는 호스트 동작을 실제 Claude Code 2.1.336, Codex 0.173.0, Windows 11에서 확인한다. 제품 코드는 쓰지 않는다.

| ID | 질문 | 방법 | 통과 조건 |
| --- | --- | --- | --- |
| Q1 | Codex가 HTTP MCP 서버에 붙고, 서버가 늦게 뜨거나 내려가면 어떻게 되는가 | 서버를 늦게 띄우거나 중간에 끊고 `codex exec` | 연결·재시도 동작 기록 |
| Q2 | Codex `mcp_tool` 훅의 결과가 UserPromptSubmit·SessionStart에서 컨텍스트로 들어가는가 | 표식 문자열을 돌려주는 도구 | 모델이 표식을 답함 |
| Q3 | Codex `commandWindows`는 어떤 셸로 실행되는가. 공백·한글 경로가 되는가 | 셸 판별 스크립트를 공백·한글 경로에 둠 | 셸 종류와 성공 여부 기록 |
| Q4 | 훅 출력의 한글이 깨지지 않는가 | command·mcp_tool 훅이 한글 표식 반환 | 모델이 한글 표식을 그대로 답함 |
| Q5 | Codex가 `tools/call`에 `_meta`(threadId, sessionId)를 보내는가. 헤더는 무엇인가 | 서버 요청 기록 | 필드 유무 기록 |
| Q6 | `disabled_tools`로 숨긴 도구를 `mcp_tool` 훅이 호출할 수 있는가 | 훅 전용 도구를 숨김 | 호출 성공 여부 기록 |
| Q7 | Codex Stop 훅에서 `mcp_tool`이 반환한 `decision: block`이 한 번 더 진행시키는가 | Stop 훅 | 추가 턴 발생 여부 |
| Q8 | Claude Code에서 Q1·Q2·Q4·Q7에 해당하는 동작(http 훅 포함) | 사용자가 별도 터미널에서 스크립트 실행 | 같은 기준 |
| Q9 | Claude SessionStart 훅이 띄운 프로세스가 세션 종료 뒤에도 살아남는가 | 분리 실행한 하트비트 프로세스 | 종료 뒤에도 갱신됨 |
| Q10 | (1판 기준, 2판부터 사용자별 포트로 바뀜) 포트 47821이 예약 범위·사용 중 포트와 겹치지 않는가 | `netsh int ipv4 show excludedportrange`, `netstat` | 겹치지 않음 |

- 스파이크 파일은 `spikes/m0/`에 둔다. 표준 라이브러리만 쓰는 Python으로 작성해 호스트 동작만 본다. rmcp·axum의 Windows 빌드는 M1·M2에서 확인한다.
- Claude Code는 이 환경의 Bash에서 인증되지 않으므로(사용자 전역 지침) Q8·Q9는 사용자가 일반 터미널에서 실행한다.
- 결과는 [m0-spike.md](m0-spike.md)에 기록한다.

## M0b 남은 호스트 계약

| ID | 질문 | 통과 조건 |
| --- | --- | --- |
| B1 | Claude: (1) `headersHelper`가 어느 셸에서 실행되고, 셸별 exe 호출 형식(spec 3절)이 그대로 동작하는가. (2) 도우미의 조상 프로세스 목록에 같은 세션의 exec 형식 훅의 부모 프로세스(pid, 생성 시각)가 들어 있는가. (3) exec 형식 훅 환경에 `CLAUDE_PROJECT_DIR`가 있고, 모델이 `cd`한 뒤와 `/clear` 뒤에도 세션 시작 루트를 가리키는가. 모델의 `cd`가 `/clear` 뒤 훅 `cwd`에 남는가. (4) 도우미를 언제 다시 실행하는가(연결, 재연결, 401). (5) 로컬 마켓플레이스에서 `~/.membaton/claude-plugin`이 설치되고 플러그인 훅이 exec 형식을 받는가. (6) SessionStart `systemMessage`가 사용자에게 보이는가 | 도우미·훅이 기록한 argv, 부모·조상 프로세스, 환경변수, 실행 시각, 서버가 받은 헤더, 화면 확인 (V01, W01, W13, W15, X05, Y04, Y06, Y07) |
| B2 | Codex `http_headers_helper`(문서로 존재 확인)의 작업 폴더·셸·환경·제한 시간, 언제 다시 실행하는가(연결마다, 401 뒤) | 도우미가 기록한 값과 실행 시각. 결과로 Codex 파생 자격 만료를 정함 (V07, X15, Y05, Y16) |
| B3 | Codex `_meta.sessionId`가 훅 입력 `session_id`와 같은 값인가. 모델이 셸 명령에서 `cd`한 뒤에도 훅 `cwd`가 세션 폴더인가 | 같은 실행의 값 비교 (V01, Y06) |
| B4 | command 훅의 Stop `{"decision":"block"}` 출력이 두 호스트에서 한 번 더 진행시키는가. Codex에 압축 직후 SessionStart가 있는가 | 추가 턴 발생, 압축 이벤트 기록 |
| B5 | 프록시 환경변수가 있을 때 두 호스트의 127.0.0.1 MCP 요청이 프록시로 가는가 | 로깅 프록시 기록 (V20) |
| B6 | 포트를 다른 프로세스가 먼저 잡았을 때(데몬의 `/health` 응답을 흉내 내는 리스너 포함), 훅·헤더 도우미·CLI와 호스트 MCP 요청이 보내는 자격 | 가짜 리스너가 받은 Authorization에 원 토큰 0건, 파생 자격만(호스트 MCP 경로) (V09, W10, X04, Y05). 다른 계정 시험은 계정을 만들 수 있을 때만 |

- Claude 쪽 B1·B4는 사용자 실행이 필요하다(이 환경의 Bash에서 Claude 인증이 안 됨). 실행 스크립트는 M0과 같은 방식으로 만든다.
- 시험용 Codex 실행에는 `-c features.hooks=false`로 사용자 훅을 끄고 시험 훅만 `-c`로 넣는다. `--ignore-user-config`만으로는 claude-mem 훅이 돌았다(M0).

## M1 시험

| 영역 | 시험 |
| --- | --- |
| 범위 | 범위 식별 표(대소문자, 드라이브 문자, 한글·공백 경로, worktree, 비 Git 폴더, 홈·루트 거절). 세션 `project_id`는 처음 등록 값에서 바뀌지 않고 같은 프로젝트 안 worktree 이동만 반영(X01). Claude는 `CLAUDE_PROJECT_DIR`가 없으면 등록하지 않음(Y06). Claude MCP 요청은 프로세스 키로 정확한 세션에 묶이고, 같은 프로젝트의 두 Claude 세션 쓰기가 섞이지 않음(Y04). git 2초 제한·실패 시 `(unknown)`(Y03, Y09) |
| 수명 | 대체 시 revision +1과 새 seq. 재확인 없는 재쓰기는 만료 불변. 365일 절대 상한. 체크포인트 만료가 출처와 무관. 살아 있지 않거나 다른 프로젝트 출처 거절. forget 연쇄와 restore 복원. 대체는 연쇄하지 않음. 묘비가 `event_id` 재전송과 에이전트 topic 쓰기를 막음. 삭제 뒤 id·seq 재사용 없음. 에이전트가 user 결정을 대체·forget하지 못함 |
| 수명 2 | 체크포인트 출처의 전이 폐포가 `memory_source`에 들어가, 중간 체크포인트를 물리 삭제한 뒤에도 forget·purge 연쇄가 끝까지 감(Z04). 만료된 머리 뒤 쓰기가 새 사슬을 시작(고유 색인 위반 없음). 사슬 첫 쓰기의 `verified_ms = occurred_ms`, 같은 HEAD 재쓰기는 만료 불변, `branch`·`head_sha`는 쓰는 시점의 git 값(턴 안의 `git switch -c`·커밋 반영, X02). 출처 행을 prune해도 `memory_source` 복사 제목이 남음. restore가 `forgotten_from`대로 되돌리고, 유예 중 새 active가 있으면 거절. purge 뒤에도 묘비가 재쓰기를 막음. purge가 이미 잊히거나 축출된 의존 체크포인트와 그 복사 제목까지 지움(X09). forget 연쇄도 축출된 중간 행을 지나 끝까지 감(Y10). 두 번째 forget이 묘비 충돌 없이 끝남. `event_id` 재전송 확인이 `expected_revision`보다 먼저(X16), 잊힌 `event_id` 재전송은 "잊힘"(Y10). 같은 id 다른 내용은 충돌 |
| 시계 | 모든 쓰기가 `:now`로 찍힘. 35일 꺼 둔 뒤: 그동안 실제 만료된 항목이 바로 숨고, 켠 직후 쓴 체크포인트가 30일 수명을 가짐(Z01). 10분짜리 +30일 글리치: 돌아오면 점프 해제, 그동안 쓴 행은 미래 시각이라 수명이 길어질 뿐 지워지지 않음. 점프 크기가 1시간 넘게 바뀌면 받아들이기 창이 다시 시작(Z05). 상한 축출은 `seq` 순(Z06). 5일 꺼 둔 뒤: 1시간 사용 후 받아들임, 45분 사용 후 다시 꺼도 다음 켤 때 받아들임. -2일 점프: 1시간 뒤 받아들이고 잘못된 만료가 풀림(그 구간에 실제 만료된 항목도 다시 보임, 문서화). 90분 지속된 잘못된 시계: 받아들인 뒤 24시간 물리 삭제 보류로 손실 0. 작은 역행 반복: 되살아남 0. "최신"은 `seq` 순 (X06, Y01, Y02) |
| 정화 | 제목 줄바꿈(LF, U+2028·U+2029)으로 가짜 줄을 만들 수 없음. Cf·bidi·Tag·Co·변형 선택자·제어 문자 제거, 여러 줄 필드는 LF만 남음. 80자·2,000자·evidence 1,000자·branch 100자·체크포인트 필드 상한. nonce 구분자 |
| 가리기 | 패턴별 표본, `evidence` 포함. base64(40자)·base64url(24·43자) 무작위 토큰은 가려짐. UUID(접두 UUID 포함), 경로, URL, branch 이름, kebab 키는 가리지 않음(이 저장소 문서 묶음에서 이런 문자열의 오탐 0, 남은 오탐은 목록으로 기록해 검토, X10, Y08, Z03). 한쪽만 NULL인 `head_sha`는 재확인으로 치지 않음(Z07). 전각 콜론이 든 평범한 메모(`토큰：24시간 만료`)는 저장됨. 전각 우회 비밀은 NFKC 사본으로 가려져 저장됨 |
| 주입 | U1 잘라내기 순서(4번 블록 → 에이전트 결정 → CLI 결정 → why·verified·changed, 마지막 단계는 낮춘 예산으로), 호스트 상한(Claude 9,000자, Codex 추정 2,200토큰), 중앙값·최대 체크포인트 산술, `git switch -c` 직후 worktree 최신 체크포인트 전문, 다른 branch의 더 새 체크포인트 안내 줄은 잘리지 않음, detached HEAD(X13) |
| 커서 | `/hook/ack`까지만 전진, ack는 내준 최대 seq를 넘지 못하고 커서는 줄지 않음, 훅 시간 초과 때 다음 프롬프트에 다시 나옴, "외 N건"이 다음 프롬프트에 나옴 (X07, Y13) |
| 검색 | `인증을`이 `인증에서`를 찾음, `인증서버`가 `서버 인증서`에 오탐하지 않음, `결과`·`경로`·`추가`·`속도`·`회의`·`평가`가 자기 문서를 찾음, `Redis를 캐시`가 `Redis 캐시 설정`을 찾음, `인증에서는`이 `인증`을 찾음, `Redis에서는 캐시`가 `Redis 캐시 설정`을 찾음(Y11), `가나다`가 `가나 나다`에 맞지 않음(X08, X16), 1음절 질의는 instr, AND 0건이면 OR |
| 설정 | sparse 저장, BOM, 원자적 쓰기, 기간 문법, 깨진 파일에서 prune 정지, 환경변수 이름 규칙과 "아니오" 키 무시 |

## M5 시험

- 수명: prune·forget 연쇄·묘비·restore를 실제 데몬에서 다시 확인한다.
- 시험 데몬은 디버그 빌드를 `MEMBATON_TEST_HOME`과 시험 변수를 준 채 `membaton daemon run`으로 직접 띄운다(`ensure`의 최소 환경은 시험 변수를 넘기지 않는다, Y12).
- 만료 카나리아: `MEMBATON_TEST_CLOCK_OFFSET_MS`로 시계를 옮기고 `membaton prune`으로 점프를 받아들인 뒤, 24시간 삭제 보류를 넘기도록 시계를 한 번 더 옮겨 30일·90일 만료와 유예 뒤 물리 삭제를 확인한다(X12, Z07). M6 3~7일 안에는 만료가 오지 않기 때문이다 (W20).
- purge(V05, W16): 디버그 빌드에서 `MEMBATON_TEST_NO_REDACT=1`로 가리기를 끄고, 서로 다른 무작위 가짜 비밀 20개를 저장한다. purge 전에 각 비밀의 고유 8바이트 조각이 `.db`·`-wal`에서 찾아지는지 먼저 확인한다(양성 대조). `forget --purge` 뒤 같은 조각이 0건이어야 한다. FTS5는 용어를 접두 압축하므로 원문 전체 검색만으로는 판정하지 않는다. 데몬 밖 프로그램이 DB를 연 경우에는 purge가 실패를 보고하는지 따로 본다. 가리기를 켠 상태의 시험은 따로 한다.
- 한국어 평가(U2, V12)
  - 평가 세트: M4 실사용 체크포인트·결정과 이 저장소 문서에서 만든 기록 묶음(측정 전에 고정, M6 기록은 M5 뒤라 쓰지 않음)과, 그 본문을 보지 않고 작업 주제만 보고 쓴 질의 60개 이상과 정답 id(`eval/korean-queries.json`). 질의는 사람이 쓰거나, 본문을 받지 않은 에이전트가 쓴다. 측정 전에 고정한다 (W16).
  - 비교 대상: bigram과 `instr` 기준선. 지표는 recall@5, 오검색률, p95 지연. 판정은 recall@5로만 하고, 오검색률과 p95(평가 묶음을 합성으로 1만 건까지 늘려 50ms 이하 목표)는 기록한다 (X11, Y14).
  - 기준(측정 전 선언): bigram recall@5 0.85 이상이면 Lindera를 만들지 않는다.
  - 미달이면 Lindera(cargo feature `lindera`)를 만들어 같은 세트로 잰다. recall@5가 bigram보다 10점 이상 높을 때만 채택하고, 바이너리 크기와 시작 시간을 함께 기록한다.

## M6 지표 (V13)

| 지표 | 측정 |
| --- | --- |
| 인계 정확도 | 두 호스트를 오가는 인계 시나리오 10개. 목표·남은 일·다음 행동 3항목을 사람이 맞음·틀림으로 채점. 8/10 이상 |
| 오래된 기억 재등장 | 대체·forget 카나리아를 심고 주입·회상에 나온 횟수 0(만료 카나리아는 M5) |
| 프로젝트 간 누출 | 다른 프로젝트에 카나리아를 심고 나온 횟수 0 |
| 주입 토큰 | metrics 추정값과, 같은 프롬프트에서 주입 유무에 따른 실제 `input_tokens` 차이 |
| 인계 없는 세션 | 체크포인트 없이 끝난 세션 비율, 체크포인트 상한 거절률 |
| 상주 비용 | 데몬 메모리, DB·WAL 크기 증가 |
| claude-mem 비교 | 같은 기간의 claude-mem 관찰·요약 수와 비용을 서술형으로 비교. 모집단이 달라 수치 비교는 하지 않는다 |

## 파일 (M1~M5 예정)

`Cargo.toml`, `src/main.rs`, `src/lib.rs`, `src/{db,scope,policy,settings,inject,sanitize,redact,daemon,mcp,hooks,cli}.rs`, `src/search/{mod,bigram}.rs`, `tests/`, `eval/korean-queries.json`. Lindera를 만들게 되면 `src/search/lindera.rs`를 더한다.

## 의존성 (추가 시 버전 고정)

rusqlite 0.43(`bundled`, SQLite 3.54.1), rmcp =3.12.1(server, transport-streamable-http-server, macros), axum, tokio, serde, serde_json, schemars, clap, unicode-normalization, dunce, sha2, hmac, windows-sys(Known Folder, `setsockopt`, 작업 객체·프로세스 생성, 레지스트리). 훅의 HTTP 요청은 표준 라이브러리 TCP로 보내므로 HTTP 클라이언트 크레이트를 더하지 않는다. lindera 7.3(`embed-ko-dic`)은 M5 기준 미달일 때만.

## 위험

| 위험 | 대응 |
| --- | --- |
| Claude 도우미의 조상 프로세스에 훅의 부모 프로세스가 없거나(B1), `CLAUDE_PROJECT_DIR`가 훅에 없음 | Claude MCP 결속이 안 되면 MCP는 "세션 미등록"으로 실패하고 훅 주입만 동작한다(fail closed). spec 3·4절을 고치고 다시 감사. 모델 인자나 치환 경로로 범위를 정하는 방식으로 돌아가지 않음 |
| rmcp 3.x의 빠른 변경, 무상태 설정 API를 컴파일로 확인하지 않음 | 정확한 버전 고정. M2 첫 작업으로 무상태·JSON 응답 설정을 컴파일·시험 |
| 다른 계정의 포트 선점 | 사용자별 포트, `/health` HMAC 증명 뒤에만 토큰 전송, doctor 탐지(M0b B6). 선점 중에는 MemBaton이 동작하지 않음 |
| 프록시 환경 | 훅은 프록시 무시. 호스트 쪽은 M0b B5와 doctor 경고 |
| 저장된 기억을 통한 에이전트 간 오염 | 데이터 블록·nonce, 정화, 상한, 만료 연장 차단, user 결정 보호 |
| 비밀값 가리기 누락 | 최선 노력임을 문서화, NFKC 우회 거절, `forget --purge` |
| 서명 없는 exe, HKCU Run, 분리 실행이 EDR·Smart App Control에 걸림 | doctor가 HKCU Run 등록과 데몬 실행을 확인. 이 PC는 SAC 꺼짐. 배포 시 서명은 범위 밖 (V25) |
| 예약 포트 변경(Hyper-V 등) | setup·doctor가 예약 범위를 검사하고 `daemon.port`로 변경 |
| 프롬프트마다 훅 프로세스 비용 | M2에서 p95를 재고, 크면 그때 대안을 정함 |

## 명령

- M0·M0b: `python -I spikes/m0/server.py`, `codex exec ... -c features.hooks=false ...`(명령은 m0-spike.md에 기록)
- M1~: `cargo build`, `cargo test`
