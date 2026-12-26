//! One starter workspace. Installation of client hooks is always a separate explicit step.
use crate::{util,pilots};
use chrono::Datelike;
use std::{fs,io::{self,Write},path::{Component,Path}};

fn validate_target(target: &Path) -> Result<(), String> {
    if target.as_os_str().is_empty() {
        return Err("target path cannot be empty".into());
    }
    let shown = util::posix_str(target);
    for part in target.ancestors().filter(|p| !p.as_os_str().is_empty()){
        if let Ok(m)=fs::symlink_metadata(part) {
            #[cfg(windows)]
            let link={use std::os::windows::fs::MetadataExt; m.file_attributes()&0x400!=0};
            #[cfg(not(windows))]
            let link=m.is_symlink();
            if link{return Err("refusing symlink path".into());}
        }
    }
    if matches!(target.components().next_back(), Some(Component::ParentDir)) {
        return Err(format!("refusing parent directory path '{}'", shown));
    }
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink path '{}'", shown));
            }
            if !meta.is_dir() {
                return Err(format!("path exists and is not a directory '{}'", shown));
            }
            let mut entries = fs::read_dir(target)
                .map_err(|e| format!("cannot inspect '{}': {}", shown, e))?;
            if entries.next().is_some() {
                return Err(format!("directory is not empty '{}'", shown));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot access '{}': {}", shown, e)),
    }
}

fn scaffold(root:&Path)->Result<(),String>{
    validate_target(root)?;
    fs::create_dir_all(root).map_err(|e|e.to_string())?;
    let day=util::today();
    let file=format!("self/records/{day}-deployment.md");
    let readme="# Local workspace\n\nStart with `plug index`, then `plug search deployment`. The example is fictional. Edit the starter rules and remove the example when ready. Keep private facts and secrets out of records.\n\nTo connect a client, initialize local Git and commit the reviewed policy first. Run `plug init --pilot all` or name a single pilot. Review project trust in each client. Run `plug doctor` to inspect coverage. Local capture is optional.\n";
    for (rel,text) in [
        ("plug.yaml",include_str!("../../pilots/starter/config.yaml")),
        (".gitignore",include_str!("../../pilots/starter/ignore.txt")),
        ("self/RULES.md",include_str!("../../pilots/starter/rules.md")),
        ("self/style.md",include_str!("../../pilots/starter/style.md")),
        ("self/facts/stack.md",include_str!("../../pilots/starter/stack.md")),
        (file.as_str(),include_str!("../../pilots/starter/deployment.md")),
        ("README.md",readme),("proposals/pending/.gitkeep",""),("self/memory/.gitkeep",""),
        ("AGENTS.md",pilots::AGENTS_MD),("CLAUDE.md",pilots::CLAUDE_MD),("GEMINI.md",pilots::GEMINI_MD),
    ]{
        let path=root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).map_err(|e|e.to_string())?;
        let text=text.lines().filter(|l| !l.contains("<tool-1>") && !l.contains("<tool-2>"))
            .map(|l|if l.starts_with("# Entry Plug Map ("){ "# Entry Plug Map" }else{l}).collect::<Vec<_>>().join("\n")
            .replace("{version}",util::VERSION).replace("{today}",&day.to_string())
            .replace("{month}",&day.format("%Y-%m").to_string()).replace("{next_year}",&(day.year()+1).to_string());
        writeln!(fs::File::create_new(path).map_err(|e|e.to_string())?,"{text}").map_err(|e|e.to_string())?;
    }
    Ok(())
}
pub fn run(args:&[String])->i32{
    let [target]=args else{eprintln!("usage: plug init <empty-directory>");return 2};
    match scaffold(Path::new(target)) {
        Ok(())=>{println!("Created a local workspace. Inside it, run plug index and plug search deployment. See README.md to connect a client.");0}
        Err(e)=>{eprintln!("init: {e}");1}
    }
}
