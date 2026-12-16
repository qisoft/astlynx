# Publishing Astlynx

A successful push to main runs the checks, creates the synchronized version commit and dispatches publish.yml on that commit. The workflow accepts only the expected main revision with the release bot identity and the three version files. PR jobs have no publication credentials. Forks must adapt the explicit repository guard.

## Credentials

The repository token needs contents write for the version commit and actions write for dispatch. The release job uses contents read and id-token write. Check branch protection before enabling pushes from the bot.

For the first release configure GitHub Actions repository secrets under Settings → Secrets and variables → Actions.

- `CARGO_REGISTRY_TOKEN` must allow creating and updating the astlynx crate. Restrict its scope and lifetime.
- `NPM_TOKEN` must permit creating the unscoped astlynx package. Use a short-lived granular read/write token with Bypass 2FA enabled for automated publishing.

After bootstrap, configure trusted publishing independently in [npm](https://docs.npmjs.com/trusted-publishers/) and [crates.io](https://crates.io/docs/trusted-publishing). Select GitHub Actions, owner qisoft, repository astlynx, workflow filename publish.yml, and no environment. Remove and revoke each bootstrap token once trust is configured. Without a secret the corresponding job uses OIDC. npm provenance records the release commit.

## Validation and recovery

All four runners build from the same commit, verify the launcher version and load bundled languages. The release job checks executable headers, packs the native files, installs the resulting archive in a temporary prefix, runs the CLI and performs both registry dry runs. The npm package includes the grammar licenses. Cargo builds the source package independently.

The publish step checks main again, queries each exact version and skips versions already present. Registry errors other than 404 fail the run. Uploads are sequential, with crates.io first. The registries cannot be updated atomically. If one upload fails, fix the credentials or service issue and rerun the failed job. To retry the current version from scratch, select Actions → Publish Astlynx → Run workflow on main with the SHA field empty. This does not bump the version. If main has advanced, let checks process the newer commit.

Use `python3 scripts/registry-status.py` from the release checkout to confirm availability. Check published installations with `astlynx --version`. Versions are immutable. Ship a new commit to correct an artifact.
