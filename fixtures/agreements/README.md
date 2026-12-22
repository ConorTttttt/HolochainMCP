# Agreement fixtures

`aggregate_payment` is copied unchanged from Unyt's `smart_agreement_library` at the
revision that `profiles/unyt-1.0.toml` pins (MIT; see `LICENSE-smart_agreement_library`).

The other three are broken on purpose, and each is a copy of it with one change:

| Directory | What is wrong | Rule |
| --- | --- | --- |
| `float_amounts` | adds amounts as floats | `amounts.float` |
| `undeclared_role` | its agreement uses a role that the template does not declare | `roles.undeclared` |
| `locks_under_any` | the code locks funds and the agreement lets anyone execute | `executor.lock_needs_authorised` |
