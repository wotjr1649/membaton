# MemBaton

Claude Code와 Codex가 필요한 작업 기억을 공유하고, 오래되거나 유효하지 않은 기억을 정리하는 Rust 프로젝트를 준비합니다.

현재 저장소에는 공유 대화의 전체 기록과 설계 분석을 보존했습니다. Rust 애플리케이션 구현은 아직 시작하지 않았습니다.

- [문서 안내와 수집 범위](docs/shared-chat/README.md)
- [읽기 좋게 정리한 전체 주요 대화](docs/shared-chat/organized-conversation.md)
- [심층 분석과 요구사항 정리](docs/shared-chat/analysis.md)
- [원문 순서의 전체 대화 HTML](docs/shared-chat/archive.html)
- [도표와 비교 화면](docs/shared-chat/visuals.md)
- [누락 검증 결과](docs/shared-chat/verification.md)
- [MemBaton PoC 설계 기록: 의도·명세·계획·검토](docs/changes/0001-membaton-poc/)

## 저장소 구조

| 경로 | 내용 |
| --- | --- |
| `docs/changes/` | 변경별 설계 기록(의도, 명세, 계획, 검토). 구현은 명세 감사가 PASS인 판을 따른다 |
| `docs/shared-chat/` | 공유 대화 보존본. 바이트 해시로 검증하므로 고치지 않는다 |
| `spikes/` | 호스트 동작 확인용 일회성 시험 코드. 제품 크레이트에 들지 않는다 |
| `scripts/` | 보존본 검증 스크립트 |
| `Cargo.toml`, `src/`, `tests/`, `eval/` | Rust 크레이트 하나(M1부터) |

에이전트 지침은 [AGENTS.md](AGENTS.md) 하나다. Codex와 Claude Code(공식 문서 기준 2.1.277 이상, `CLAUDE.md`가 없을 때) 모두 이 파일을 읽으므로 `CLAUDE.md`는 두지 않는다.

문서는 한국어로 작성했습니다. 별점·버전·라이선스 등 제품 정보는 원래 대화 당시의 기록으로 보존했으며, 현재 정보로 갱신한 값이 아닙니다.

검증은 외부 패키지 없이 다음 명령으로 다시 실행할 수 있습니다.

```powershell
python scripts/verify_archive.py
```
