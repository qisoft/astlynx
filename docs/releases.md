# Publishing Astlynx

Every push to main runs checks. If the version changes, CI commits the synchronized manifests and dispatches publish.yml on that commit. The workflow accepts only the expected main revision with the release bot identity and the three version files. PR jobs have no publication credentials. Forks must adapt the explicit repository guard.

## Versioning

Astlynx uses one stable SemVer number in Cargo.toml, Cargo.lock and the root package.json. Run `astlynx --version` to see the CLI version. MCP reports the same build version during initialization. Language packages, including the Go example, have their own versions.

The planner processes first-parent commits in chronological order. It skips the `docs` type even with a breaking change marker. A batch containing only documentation commits since the last release leaves both registries untouched. In a mixed batch, `fix:` followed by `docs:` produces one patch bump. A squash or merge counts once. For GitHub merge commits, use a Conventional Commit PR title.

| Commit | Change from 1.2.3 |
| --- | --- |
| `docs: update README` or `docs(cli): add examples` | 1.2.3 (unchanged) |
| `feat(cli): add a command` | 1.3.0 |
| `fix!: remove a flag` or a `BREAKING CHANGE:` footer | 2.0.0 |
| Any other commit, including plain messages | 1.2.4 |

Breaking changes also advance the major version before 1.0. Counting starts with the commit that introduces scripts/version.py. The latest successful main run catches up on pending commits. Older runs skip superseded heads. The bot uses a normal push with the repository token and requires permission to write main. A rejected push leaves main unchanged. Rerun the latest checks after fixing permissions. The bot's release commit marks the last processed change. Keep main history intact and pull before pushing more changes.

Use Python 3.11+ and a full checkout. Run `python3 scripts/version.py check` to verify consistency, `python3 scripts/version.py plan` to preview the next version and `python3 scripts/test_version.py` to exercise the planner. Leave version edits to CI. After the version commit, [Publish Astlynx](../.github/workflows/publish.yml) builds and publishes the matching CLI and crate.

## Credentials

The repository token needs contents write for the version commit and actions write for dispatch. The release job uses contents read and id-token write. Check branch protection before enabling pushes from the bot.

### npm

The publish job uses [npm trusted publishing](https://docs.npmjs.com/trusted-publishers/) exclusively. No npm token is stored in GitHub. npm CLI 11.5.1+ exchanges the GitHub OIDC identity for a short-lived credential. The release runs on a GitHub-hosted runner with id-token write permission and records provenance.

npm requires an existing package before a maintainer can bind its publisher. For the first version, use an interactive npm login and approve publication of the verified four-platform archive with 2FA. With a recent npm CLI, register and inspect the publisher as a maintainer.

```sh
npm trust github astlynx --repo qisoft/astlynx --file publish.yml --allow-publish
npm trust list astlynx
```

Leave the environment blank. Allow direct publishing for automatic releases. A stage-only configuration would require human approval per release. Complete a successful OIDC publication within two days of setup to validate the trust. Revoke obsolete npm automation tokens in the account settings.

### crates.io

The `CARGO_REGISTRY_TOKEN` GitHub Actions secret grants permission to create and update the astlynx crate. Restrict its scope and lifetime. To use [crates.io trusted publishing](https://crates.io/docs/trusted-publishing), configure GitHub Actions, owner qisoft, repository astlynx, workflow filename publish.yml, and no environment. Remove the secret after configuring trust to enable OIDC, then revoke the old token.

## Validation and recovery

All four runners build from the same commit, verify the launcher version and load bundled languages. The release job checks executable headers, packs the native files, installs the resulting archive in a temporary prefix, runs the CLI and performs both registry dry runs. The npm package includes the grammar licenses. Cargo builds the source package independently.

The publish job checks main and queries each exact version before dry runs. It skips both verification and upload for a version already present because npm rejects even a dry run for an existing version. Registry errors other than 404 fail the run. Uploads are sequential, with crates.io first. The registries cannot be updated atomically. If one upload fails, fix the credentials or service issue and rerun the failed job. To retry the current version from scratch, select Actions → Publish Astlynx → Run workflow on main with the SHA field empty. This does not bump the version. If main has advanced, let checks process the newer commit.

Use `python3 scripts/registry-status.py` from the release checkout to confirm availability. Check published installations with `astlynx --version`. Versions are immutable. Ship a new commit to correct an artifact.
