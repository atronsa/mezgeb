# Release and go-live

[Documentation](../README.md) · Step [4.04](../roadmap/phase-4-finalization/04-release-candidate.md)

Going live is a **reversible, criteria-driven decision, not a deadline**. These
documents make that decision explicit.

| File | What |
|---|---|
| [go-no-go.md](go-no-go.md) | The criteria that must all be true before the authoritative ledger is flipped to Mezgeb, and who signs off |
| [cutover-plan.md](cutover-plan.md) | The step-by-step cutover and its rollback: freeze → final replay check → flip the flag → old ledger becomes the shadow → rollback triggers and procedure |

The release candidate itself (`v1.0.0-rc.1`) is tagged when the buildable gates
are green; the **cutover happens only when the go/no-go criteria are met**,
which may be well after the tag. Shadow mode should have run **at least 30 clean
days** before the flip.
