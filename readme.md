Ad-Astra is a Terraform-like infrastructure as code tool for Rust. It takes the shape of a library, where you define your infrastructure graph and apply it via library calls in the same application. It's intended to be used directly, but by building into your own management harness, embedding in other applications, or by wrapping in the provided `app` CLI builder helper.

It's more explicit, more powerful, and simpler than Terraform. Here's a few things it can do generally, clearly and easily that Terraform can't (yet, or without specific new features):

- Rolling replace

- Creating an AMI (e.g. setting up a VM, snapshotting it's disk, turning the snapshot into an AMI, then discarding the VM/disk/snapshot)

- A->B for create, then A->B for delete relations. This is (incomprehensibly) required by IIRC Google Site Verification which you need for Cloud Run certs

- Creating K8S resources in the same apply that a K8S cluster is created

# Infrastructure as code (IaC)

This is generally two things:

1. You define your infrastructure in code.

   This is in comparison to using a UI or making manual calls to create things.

   You can manage it with version control, use standard code review workflows, and it can be reviewed and updated without privileges - including by AI.

2. It's declarative

   Unlike AWS/GCP client libraries, etc. where you make a call to "create" a resource, or "delete" another resource, you just define a graph and the library calculates the changes that should be made. This is generally simpler even for fairly complex changes you'd need complex imperative scripts for, and prevents mismatches for paired operations (create/delete) increasing safety and reducing bugs.

   You could probably technically call a script that uses `gcloud` to create all the resources an IaC script, but that's not typical usage. And the library itself isn't typically called IaC either.

Ad-Astra is both of these.

Ad-Astra has the following model:

- You define a graph

  The graph consists of resources and dependencies between resources.

- Dependencies can carry values, like "VM A's disk ID will be the ID output of disk B"

- Dependencies are strong or weak

  A strong dependency means the dependee must exist as long as the dependent (e.g. disk B can't be deleted until VM A is).

  A weak dependency means that the value is all that matters, and any resources that were involved in its creation can be deleted as soon as the value is obtained - things like calculations, or random password generation.

- You specify graph "roots" - effectively strong dependencies on resources that you expect to exist once the apply is complete.

- Once you've defined your graph, you `apply` it - the graph will be evaluated, resources created, etc. all following the defined specification.

One other unique feature of Ad-Astra is the "previous" and "delete" (and "previous"'s "delete") pseudo-nodes. "previous" refers to the previous instances of a node that's replaced. "delete" refers to the act of a node being deleted. These allow you to explicitly order replacements and other complex scenarios generally (rolling replace, ephemeral resources) without relying on narrow 1-off hacks like a "create_before_delete" flag or "ephemeral" resources which add unnecessary graph coloring.

# Using it

## Resources

Right now there are two main sources for resources:

- You can use Terraform/OpenTofu providers directly via the Ex-Terra integration

  Find providers for your use case on https://opentofu.org/registry/ or https://registry.terraform.io/

  Use `exterra-adastra-download` (from crate `exterra-adastra`) to download the providers you want to use. You'll need to have these downloaded when compiling (for the type information) or running. It has three modes: 1. Download the providers in the lockfile. 2. (with `--add`) Download and add a provider to the lockfile. 3. (with `--add-signer` too) Also store the signer for the provider in the signers file.

  Use `exterra_adastra::generate` in e.g. `build.rs`, which takes a provider binary and produces graph node definitions. You give your generated module a name, like `google`, then you can use `exterra_adastra::import!(pub google)` to create the module, and then `google::register` to register it for use.

- You can define custom resources in Rust

  Define your resource with `resource!` which handles coordinating various types/state/metadata (or define your struct and implement `ResourceType` directly).

## Runtime

You need three things:

- `Graph` - this defines what infrastructure you want

- `State` - this documents what infrastructure you currently have

- `Registry` - this is where you register the code for the resources in the graph/state. Specifically important for the state, which might have resources that don't appear in the graph any more

Once you have those built you can run these main actions:

- `apply` - make changes so that the state matches the graph

- `diff` - compare the state to the current graph

- `refresh` - check for changed values in the state (returns a new state)

To delete everything, do `apply` with an empty graph.

You can write your own executables to expose these operations to users/CI as suits your workflow, but there's an `app` helper which takes a graph and produces a `terraform`-like CLI that supports S3-compatible state storage.

## Migrating from Terraform

This crate also contains a binary `exterra-adastra-migrate` which can generate `adastra` code from Terraform config or state files.

## Other things

There are also helpers for persisting state to S3-like storage.

I recommend using UUIDs or some other totally random ID for all IDs. If you use something with meaning, you may need to rename it later or live with a resource with a misleading ID. Every node has a "descriptor" which you can use to give a clean human name, which can be replaced at any time without triggering modifications or replacement.

### End to end examples

In [./source/examples](./source/examples)

### Macro reference

#### `resource`

Create a normal, full lifecycle resource type:

```rust
resource! {
    #[type_id = STR_LIT]
    VIS NAME;

    $(
        #[ATTR]*
        registration {
            $(
                #[ATTR]*
                VIS? FIELD: TYPE,
            )*
        }
    )?

    #[ATTR]*
    inputs {
        $(
            #[ATTR]*
            #[inert | replace | update]
            $(#[ephemeral])?
            $(#[sensitive])?
            VIS? FIELD: TYPE,
        )*
    }

    #[ATTR]*
    outputs {
        $(
            #[ATTR]*
            $(#[ephemeral])?
            $(#[sensitive])?
            VIS? FIELD: TYPE,
        )*
    }

    $(
        #[ATTR]*
        state {
            $(
                #[ATTR]*
                VIS? FIELD: TYPE,
            )*
        }
    )?

    $(
        #[ATTR]*
        delete_params {
            $(
                #[ATTR]*
                $(#[sensitive])?
                VIS? FIELD: TYPE,
            )*
        }
    )?

    async fn create(ctx, inputs) {
        // -> Result<TypedCreated<NAMERegistration>, OpError>
    }

    async fn update(ctx, instance, inputs) {
        // -> Result<TypedCreated<NAMERegistration>, OpError>
    }

    async fn delete(ctx, instance, inputs) {
        // -> Result<(), OpError>
    }

    async fn fetch(ctx, instance) {
        // -> Result<NAMEOutputs, OpError>
    }

    async fn refresh(ctx, instance) {
        // -> Result<Option<TypedObserved<NAMERegistration>>, OpError>
    }

    async fn import(ctx, data) {
        // -> Result<TypedObserved<NAMERegistration>, OpError>
    }
}
```

Create a stateless resource type, that just needs `create` (shorthand).

```rust
resource! {
    #[type_id = STR_LIT]
    #[stateless]
    VIS NAME;

    $( #[ATTR]* registration { $( #[ATTR]* VIS? FIELD: TYPE, )* } )?

    #[ATTR]* inputs {
        $( #[ATTR]* $(#[inert | replace | update])? $(#[ephemeral])? $(#[sensitive])? VIS? FIELD: TYPE, )*
    }

    #[ATTR]* outputs {
        $( #[ATTR]* $(#[ephemeral])? $(#[sensitive])? VIS? FIELD: TYPE, )*
    }

    async fn create(ctx, inputs) {
        // -> Result<TypedCreated<NAMERegistration>, OpError>
    }
}
```

Create an "expander" resource type, like for-each:

```rust
resource! {
    #[type_id = STR_LIT]
    VIS NAME;

    $( #[ATTR]* registration { $( #[ATTR]* VIS? FIELD: TYPE, )* } )?

    #[ATTR]* inputs {
        $( #[ATTR]* $(#[sensitive])? VIS? FIELD: TYPE, )*
    }

    #[ATTR]* outputs {
        $( #[ATTR]* $(#[ephemeral])? $(#[sensitive])? VIS? FIELD: TYPE, )*
    }

    async fn expand(ctx, inputs) {
        // -> Result<(Graph, Field<NAMEOutputs>), OpError>
    }
}
```

Then use it like:
```rust
resource! {
    #[type_id = "example:nix_image"]
    pub NixImage;
    inputs { #[replace] derivation: String }
    outputs { name: String, file: String }
    async fn create(ctx, inputs) { Ok(TypedCreated::new(NixImageOutputs { .. })) }
    async fn update(ctx, instance, inputs) { .. }
    async fn delete(ctx, instance, params) { .. }
    ...
}
let nixos = BuildNixImage { id, descriptor, derivation }.build().add(&mut graph);
```

#### `record`

```rust
#[record]
VIS struct NAME {
    $( #[ATTR]* $(#[inert | replace | update])? $(#[expiring])? $(#[sensitive])? VIS? FIELD: TYPE, )*
}
```

Make a field value from a struct. Produces a `BuildNAME`/`NAMEInput` builder and `NAMERef` reference types.

#### `inline`

```
inline!(
    &mut adastra::Graph,
    adastra::NodeId,
    Into<String>,
    (#[sensitive]? IDENT ( : TYPE )? = EXPR, *) -> {
        ATTR* #[expiring]? #[sensitive]? VIS? IDENT : TYPE,
        *
    } {
        ...
        return Result::<Outputs, adastra::OpError>::...;
    },
)
```

like:
```rust
inline!(&mut graph, NodeId::new("ABCD-1234"), "public URL of the uploaded image", (image = image.clone()) -> { url: String } { ... })
```

# Comparisons

## Terraform

I think Terraform's graph model isn't very good, and they ended up tacking on one-off hack solutions for specific issues, rather than innovating on the fundamental graph model. I think that Ad-Astra is easier to understand by being obvious and explicit, more powerful (in a near-CS sense) and as a consequence simpler.

They also explicitly rejected supporting robust local development making it harder to work around model limitations (e.g. you need to manage overrides, special global cache dirs, custom scripts to hack around local provider maintenance, you get lots of noisy warnings).

They added support for real languages briefly but their CDK was both poorly written (lots of bugs, a disastrously unhygienic data model mixing up inert and substitutional values, completely broken import, extremely complicated setups with multiple node package dirs and up to 3 levels of code generation) and imposed arbitrary additional resource naming restrictions, I think because somehow this was a joint venture with AWS where the AWS contributions were sandwiched by Hashicorp on either side?

Ad-Astra only supports Rust. The goal is to support Rust, and support it well.

## Pulumi

I only tried Pulumi briefly, but my impression was that their idea for beating Terraform was to add new features. Instead of addressing the underlying graph model, they threw the kitchen sink at it. There are lots of half implemented (dynamic providers, only 2/4 languages support it) features. I tried their Terraform import and it produced not even close to syntactically valid generated code, and that was after deleting a significant portion of my stack that it just outright refused to handle (with unintelligible error messages IIRC). By this I mean I think it reflects on the overall engineering quality.
