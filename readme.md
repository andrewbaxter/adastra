This is a Terraform-like IaC library for Rust. It's intended for building into your own management harness, or embedding in other applications.

- It can use Terraform/OpenTofu providers - you download them, then call `TODO` (maybe in `build.rs`) to build the rust interface to use them in adastra
- Wrap it in your own program to execute the graph
- All resource nodes have pseduo "previous" and "delete" nodes which allow you to order creation/deletion relative to other versions, creations and deletions. This allows creating temporary resources and doing things like rolling replacements
- Dynamic "expander" resources can instantiate subgraphs at runtime
- Can produce sanitized state files that can be used for e.g. automated review
