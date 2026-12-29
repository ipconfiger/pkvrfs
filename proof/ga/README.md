# proof/ga

GA evidence matrix per frozen release candidate (EN-32).  Layout:

    proof/ga/<version>/
      INDEX.json       per-KPI target/measured/gate/evidence/build id/date/expired
      soak/            hourly metrics, fault timeline, slope stats, six audits
      gates.json       last 7 nights of nightly gate verdicts + run links
      drills/          drill records with the candidate build id (EN-31, AV-12)
      release.json     artifact digest, signature, provenance, SBOM (EN-30)
      open-issues.md   remaining issues with severity/impact/workaround/owner
      DECISION.md      verdict, signatories, date

ci/ga_report.py --version <ver> --build-id <sha> --write-index fails when any
non-conditional KPI is not proven, evidence is expired or has a different build
id, a red assertion remains open, a skip allowlist entry expired, or a required
evidence file is missing.  No candidate has been evaluated yet; no placeholder
proof/ga/<version> directory is checked in.
