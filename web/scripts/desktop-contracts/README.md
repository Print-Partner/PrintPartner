# Desktop wire schemas

`schemas/` holds the draft-7 input and output JSON Schemas for the T-9 autosave
boundary and its semantic probe. They are the authority: edit them by hand and
review them like code. GRE-1115 deleted `web/packages/contracts`, the Zod source
they used to be exported from. The last commit with that exporter is
`4acbe1a9fbf478aafcbc2d7c13e9c08f3ca247f0` (see
[History](../../../docs/history/README.md)).

`pp-api-types` reads the schemas in two ways:

- `src/semantics.rs` embeds them and validates each payload against them before
  deserializing.
- `generate-wire-dtos` turns them into the structural DTOs in
  `src/generated.rs` with typify **0.5.0**. Ordinary builds compile the
  checked-in file and run no generator.

After a schema edit, regenerate and commit `generated.rs` (run these from `web`):

```sh
npm run contracts:generate
npm run contracts:verify
```

`contracts:verify` checks `generated.rs` and `web/scripts/rust-contracts/schemas.json`
against the Rust sources, runs the `pp-api-types` and `pp-contracts` tests with
the `codegen` feature, and checks the generated `rust-client` package. It keeps
one log per step in a fresh receipt directory. The dispatch-only
`desktop-contracts.yml` workflow runs it.

## Generated types are structural

The generated module is private. Consumers use the validated autosave DTOs
through `parse_request`, `parse_identity` and `parse_receipt`, which validate
the original JSON against its schema before building the generated
representation. Required nullable fields, integral floats such as `1.0`,
defaults and the autosave relational rules (basis, selected draft, duplicate
targets) are enforced in `semantics.rs` and `autosave.rs`, not by the schema.
