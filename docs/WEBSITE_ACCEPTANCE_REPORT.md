# Website acceptance

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Local website HEAD 376c3dd88b905cee843747ab83831589b271e026 with pre-existing tracked and untracked edits. `git ls-remote --heads origin` listed main, dev and redesign/decentralized-cloud-platform. The requested feature ref was local only.

In an isolated copy, `node scripts/generate-all.mjs` reported 30 public routes. The static HTML/SEO/link audit passed all 30. JS and MJS files passed node --check. The Playwright developer tools and interaction suites passed against loopback, including SSE fixtures, error states, keyboard tabs, explorer pagination and console routing. Mocked gateway traffic verifies UI behavior. No authenticated staging gateway or production cutover was exercised.

Published feature commit 48e75e293477505cef5ee0bf241052ad14e08865 includes the verified source, browser scripts and desktop/mobile screenshots in verification/2026-12-04-release. Chrome 158.0.8127.89 passed 150 viewport-route checks, 30 accessibility route checks, 28 mobile light-theme checks and five keyboard/theme checks. Lighthouse scores from an earlier working tree were excluded.
