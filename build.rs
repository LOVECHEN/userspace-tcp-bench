fn main() {
    let l = std::path::Path::new("vendor/lwip/src");
    let mut b = cc::Build::new();
    b.opt_level(3).include("c").include(l.join("include")).warnings(false);
    for d in ["core", "core/ipv4"] {
        for f in std::fs::read_dir(l.join(d)).expect("clone lwip into vendor/lwip") {
            let p = f.unwrap().path();
            if p.extension().is_some_and(|e| e == "c") {
                b.file(p);
            }
        }
    }
    b.file("c/shim.c").compile("lwip");
    println!("cargo:rerun-if-changed=c");
}
