# Changelog
All notable changes to this project will be documented in this file. See [conventional commits](https://www.conventionalcommits.org/) for commit guidelines.

- - -
## [v0.2.4](https://github.com/proulxdev/totem/compare/e85b183d104adff7440d21b6e3279cd376151419..v0.2.4) - 2027-01-01
#### Documentation
- update README copy, comparison tables, and FAQ - ([e85b183](https://github.com/proulxdev/totem/commit/e85b183d104adff7440d21b6e3279cd376151419)) - Cameron Proulx
#### Chores
- align crate, CLI, and APM copy with search terms - ([2ad2fff](https://github.com/proulxdev/totem/commit/2ad2fff215e14032592cd8d8b38a01003ee76e8b)) - Cameron Proulx

- - -

## [v0.2.3](https://github.com/proulxdev/totem/compare/69784096dc504de282f2b880be6ea5d54f3db42f..v0.2.3) - 2027-01-01
#### Continuous Integration
- add MSRV, package check, and crates.io publish job - ([a3c7f0f](https://github.com/proulxdev/totem/commit/a3c7f0fc0d409bca3c7ed7b1d33f0d2183022864)) - Cameron Proulx
#### Chores
- (**crate**) configure metadata, docs, and Cargo install - ([828a23d](https://github.com/proulxdev/totem/commit/828a23d62d415b9026b83e3f5038ab1ce1fac9ae)) - Cameron Proulx
- (**license**) dual-license under MIT OR Apache-2.0 - ([6978409](https://github.com/proulxdev/totem/commit/69784096dc504de282f2b880be6ea5d54f3db42f)) - Cameron Proulx

- - -

## [v0.2.2](https://github.com/proulxdev/totem/compare/6b9880b8235071c16a22a98a2dc42602106b8f3f..v0.2.2) - 2026-12-31
#### Bug Fixes
- (**hash**) encode TotemChildHash as Play-safe v1 base64 - ([6b9880b](https://github.com/proulxdev/totem/commit/6b9880b8235071c16a22a98a2dc42602106b8f3f)) - Cameron Proulx
#### Tests
- (**studio**) verify TotemChildHash survives Play mode - ([dd8a738](https://github.com/proulxdev/totem/commit/dd8a73828475db09f4daf4ee94240827f5b3fd95)) - Cameron Proulx

- - -

## [v0.2.1](https://github.com/proulxdev/totem/compare/fd29692275655dcc9a7f86d5b42b92243fd40149..v0.2.1) - 2026-12-31
#### Bug Fixes
- (**dehydrate**) preserve Rojo primary IDs across round-trips - ([0f6aec3](https://github.com/proulxdev/totem/commit/0f6aec3a743aca7b954b91552e7e9771848555a3)) - Cameron Proulx
- (**dehydrate**) strip inherited canonical root defaults - ([228ac75](https://github.com/proulxdev/totem/commit/228ac75f4d35fd162b52d5f4af886ec90f5d1f52)) - Cameron Proulx
- (**hydrate**) use Studio-safe TotemChildHash attribute - ([939ebf5](https://github.com/proulxdev/totem/commit/939ebf52b0530b6bd02f553c15bbe6206d8f7dae)) - Cameron Proulx
#### Documentation
- (**syncback**) ignore UniqueId and SlimNormalizationData - ([294bfdf](https://github.com/proulxdev/totem/commit/294bfdfb9214c08439eff4db049b817b5fbdab34)) - Cameron Proulx
- add contributor and release workflow guide - ([05a9439](https://github.com/proulxdev/totem/commit/05a9439cabc07d54a937489634d48e9536b3fc6f)) - Cameron Proulx
- update README tagline - ([c9c0e2f](https://github.com/proulxdev/totem/commit/c9c0e2fa9f4e87099040d0a486c00e28374baeb6)) - Cameron Proulx
#### Chores
- (**apm**) add git instructions and ship skill - ([3130556](https://github.com/proulxdev/totem/commit/3130556567ad53c1305c510274a9542c4b098e18)) - Cameron Proulx
- update crate, CLI, and APM descriptions - ([58e2391](https://github.com/proulxdev/totem/commit/58e239197781af9f6c981b294222bb6059dfb8df)) - Cameron Proulx
- add commit guidelines instruction - ([fd29692](https://github.com/proulxdev/totem/commit/fd29692275655dcc9a7f86d5b42b92243fd40149)) - Cameron Proulx

- - -

## [v0.2.0](https://github.com/proulxdev/totem/compare/3cf3026549d9ae4bcf265b8aa3a6152569569af6..v0.2.0) - 2026-12-31
#### Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) ban script classes by default and scope place validation - ([8866f16](https://github.com/proulxdev/totem/commit/8866f164d4580f2e7a86bbacae5666f9ed14f4fd)) - Cameron Proulx
#### Documentation
- document 3-file Rojo setup, script ban, and workflow - ([1138a14](https://github.com/proulxdev/totem/commit/1138a14ed1f14ec615a049fe974aceabc5201603)) - Cameron Proulx
#### Build system
- (**deps**) bump the github-actions group with 4 updates (#10) - ([9de1468](https://github.com/proulxdev/totem/commit/9de1468415f157c315b093c81ab0b95ef58677de)) - dependabot[bot], dependabot[bot]
- (**deps**) bump proptest from 1.11.0 to 1.12.0 (#8) - ([653ea9a](https://github.com/proulxdev/totem/commit/653ea9a18d9ef03758bf91073eeb2ce49140b6b1)) - dependabot[bot], dependabot[bot]
- (**deps**) bump zstd from 0.13.6 to 0.14.6 (#9) - ([e499b62](https://github.com/proulxdev/totem/commit/e499b62dc48dc8d6041198801e28c72d16d736d4)) - dependabot[bot], dependabot[bot]
- (**deps**) bump lz4_flex from 0.13.2 to 1.0.0 (#7) - ([1c97938](https://github.com/proulxdev/totem/commit/1c97938c6ae430092e26b358e5c4fb07f9466d5f)) - dependabot[bot], dependabot[bot]
- (**deps**) bump toml from 0.8.23 to 1.2.3+spec-1.1.0 (#6) - ([6666024](https://github.com/proulxdev/totem/commit/66660242d0d087850958114cb4170e4ecc475382)) - dependabot[bot], dependabot[bot]
- (**deps**) bump actions/upload-artifact from 4 to 7 (#1) - ([3cf3026](https://github.com/proulxdev/totem/commit/3cf3026549d9ae4bcf265b8aa3a6152569569af6)) - dependabot[bot], dependabot[bot]
#### Continuous Integration
- harden Dependabot auto-merge workflow - ([361ad73](https://github.com/proulxdev/totem/commit/361ad73242fb8de6e729645663b848bd52bd5756)) - Cameron Proulx
- group Dependabot updates and auto-merge minor/patch - ([da7311d](https://github.com/proulxdev/totem/commit/da7311da7a5162ebd2fd2b19279837bd455386ac)) - Cameron Proulx
#### Chores
- install blader/humanizer and add prose copyedit instruction - ([7be03bf](https://github.com/proulxdev/totem/commit/7be03bfd457b99679e071017a9cde1700858c109)) - Cameron Proulx
- initialize Microsoft APM - ([2b1fe0a](https://github.com/proulxdev/totem/commit/2b1fe0a4ac1937f5b38f2a5fc7500a45815d978f)) - Cameron Proulx
- manage project tools with mise and update hk and cog configs - ([e6ac959](https://github.com/proulxdev/totem/commit/e6ac959e7cc1425e09b297d5d62ece52d4e42627)) - Cameron Proulx

- - -

Changelog generated by [cocogitto](https://github.com/cocogitto/cocogitto).