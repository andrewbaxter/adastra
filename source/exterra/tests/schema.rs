use adastra::{
    ChangePolicy,
    path,
};
use adastra_exterra::codegen;
use adastra_exterra::schema::{
    ResourceDescription,
    fields,
};

fn fixture(name: &str) -> ResourceDescription {
    let text = std::fs::read_to_string(format!("{}/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    return serde_json::from_str(&text).unwrap();
}

#[test]
fn schema_marks_sensitive_and_write_only_paths_including_nested_ones() {
    let d = fixture("fake_db");
    let s = d.schema();
    assert_eq!(s.default_policy, ChangePolicy::Update);
    let no_over = Default::default();
    assert!(s.input_sensitive(&path("provider/token"), &no_over));
    assert!(!s.input_sensitive(&path("provider/region"), &no_over));
    assert!(s.input_sensitive(&path("password"), &no_over), "write-only is sensitive");
    assert!(s.input_sensitive(&path("users/3/secret"), &no_over));
    assert!(!s.input_sensitive(&path("users/3/login"), &no_over));
    assert!(s.output_sensitive(&path("admin_password")));
    assert!(s.output_sensitive(&path("users/0/secret")));
    assert!(s.output_sensitive(&path("users")), "container holding a sensitive leaf");
    assert!(!s.output_sensitive(&path("endpoint")));
    assert!(!s.has_expiring_outputs());
}

#[test]
fn fields_expose_flags_and_descriptions() {
    let d = fixture("fake_db");
    let fs = fields(&d.params);
    let f = |n: &str| fs.iter().find(|f| f.name == n).unwrap();
    assert!(!f("name").optional);
    assert!(f("size_gb").optional && f("size_gb").computed);
    assert!(f("password").sensitive && f("password").write_only);
    assert_eq!(f("type").description, Some("Engine type; a Rust keyword as a field name."));
    assert!(fields(&d.provider).iter().any(|f| f.name == "token" && f.sensitive));
}

#[test]
fn codegen_escapes_keywords_and_reserved_names() {
    let d = fixture("fake_db");
    let code = codegen::generate(&d, "x:fake_db_instance", None);
    assert!(code.contains("pub struct FakeDbInstance {"));
    assert!(code.contains("pub fn type_(self, value: impl Into<::adastra::Expr>) -> Self"));
    assert!(code.contains("pub fn name(self, value"));
    assert!(code.contains("/// Flags: optional, sensitive, write-only."));
    assert!(code.contains("pub fn endpoint(&self) -> ::adastra::Expr"));
    assert_eq!(codegen::ident("id", &["id"]), "id_");
    assert_eq!(codegen::ident("9lives", &[]), "_9lives");
    assert_eq!(codegen::camel("data.google_compute_image"), "DataGoogleComputeImage");
    let all = codegen::generate_all(&[fixture("null_resource"), d], "p");
    assert!(all.contains("pub mod null_resource {"));
    assert!(all.contains("pub const TYPE_ID: &'static str = \"p:null_resource\";"));
}
