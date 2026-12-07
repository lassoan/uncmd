//! Creates a realistic-looking developer's home folder for screenshots and
//! manual testing, so nothing real is touched:
//!
//!     cargo run -p uncmd-core --example demo_fs -- [folder]
//!
//! (default folder: `<temp>/uncmd-demo`; it is deleted and created again).
//! Also writes `<folder>/uncmd-settings.conf` (panels, favorites, toolbar
//! buttons) and prints how to start uncmd with it, leaving your own settings
//! alone.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Deterministic pseudo-random numbers (same tree every run).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

struct Demo {
    rng: Rng,
    now: SystemTime,
}

impl Demo {
    /// A modification time up to `max_days` ago.
    fn time(&mut self, max_days: u64) -> SystemTime {
        let secs = self.rng.below(max_days * 86_400);
        self.now - Duration::from_secs(secs)
    }

    fn touch(&mut self, path: &Path, max_days: u64) {
        let t = self.time(max_days);
        if let Ok(f) = File::options().write(true).open(path) {
            let _ = f.set_modified(t);
        }
    }

    /// A text file.
    fn text(&mut self, path: impl AsRef<Path>, content: &str, max_days: u64) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content.replace("\n        ", "\n")).unwrap();
        self.touch(path, max_days);
    }

    /// A binary file of `size` bytes starting with `magic` (the rest is
    /// filler, or a sparse-ish zero tail for big files).
    fn binary(&mut self, path: impl AsRef<Path>, magic: &[u8], size: u64, max_days: u64) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = File::create(path).unwrap();
        f.write_all(magic).unwrap();
        let filler = (size.min(64 * 1024)).saturating_sub(magic.len() as u64);
        let bytes: Vec<u8> = (0..filler).map(|_| self.rng.next() as u8).collect();
        f.write_all(&bytes).unwrap();
        if size > magic.len() as u64 + filler {
            f.set_len(size).unwrap();
        }
        drop(f);
        self.touch(path, max_days);
    }

    /// A picture: a gradient with a few circles, as PNG or JPEG (by extension).
    fn picture(&mut self, path: impl AsRef<Path>, w: u32, h: u32, max_days: u64) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (r0, g0, b0) = (self.rng.below(200) as f32, self.rng.below(200) as f32, self.rng.below(200) as f32);
        let circles: Vec<(f32, f32, f32, [u8; 3])> = (0..4)
            .map(|_| {
                let c = [self.rng.below(256) as u8, self.rng.below(256) as u8, self.rng.below(256) as u8];
                (self.rng.below(w as u64) as f32, self.rng.below(h as u64) as f32, 20.0 + self.rng.below(h as u64 / 3) as f32, c)
            })
            .collect();
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let mut px = [(r0 + 55.0 * fx) as u8, (g0 + 55.0 * fy) as u8, (b0 + 55.0 * (1.0 - fx)) as u8];
            for (cx, cy, r, c) in &circles {
                if (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2) < r * r {
                    px = *c;
                }
            }
            image::Rgb(px)
        });
        img.save(path).unwrap();
        self.touch(path, max_days);
    }

    /// A zip archive of (name, content) entries.
    fn zip(&mut self, path: impl AsRef<Path>, entries: &[(&str, Vec<u8>)], max_days: u64) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut z = zip::ZipWriter::new(File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
        self.touch(path, max_days);
    }

    /// A git repository folder (hidden, like the real thing).
    fn git(&mut self, repo: &Path, branch: &str) {
        let g = repo.join(".git");
        self.text(g.join("HEAD"), &format!("ref: refs/heads/{branch}\n"), 3);
        self.text(g.join("config"), "[core]\n\trepositoryformatversion = 0\n\tfilemode = false\n\tbare = false\n", 300);
        self.text(g.join("description"), "Unnamed repository; edit this file 'description' to name the repository.\n", 300);
        for k in 0..6 {
            let a = format!("{:02x}", self.rng.below(256));
            let b: String = (0..38).map(|_| char::from_digit(self.rng.below(16) as u32, 16).unwrap()).collect();
            let size = 200 + self.rng.below(6000);
            self.binary(g.join("objects").join(&a).join(b), &[0x78, 0x01], size, 30 + k * 20);
        }
        self.text(g.join("refs/heads").join(branch), "4f1c2d9e8b7a6c5d4e3f2a1b0c9d8e7f6a5b4c3d\n", 2);
        hide(&g);
    }
}

#[cfg(windows)]
fn hide(path: &Path) {
    let _ = std::process::Command::new("attrib").arg("+H").arg(path).status();
}

#[cfg(not(windows))]
fn hide(_path: &Path) {} // dot names are hidden already

fn csv(rows: usize, rng: &mut Rng) -> String {
    let mut s = String::from("id,timestamp,user,country,amount,status\n");
    let countries = ["US", "DE", "HU", "CA", "JP", "BR", "IN", "FR"];
    let status = ["paid", "pending", "refunded", "failed"];
    for i in 0..rows {
        s += &format!(
            "{},2026-{:02}-{:02}T{:02}:{:02}:00Z,user{:04},{},{}.{:02},{}\n",
            10000 + i,
            1 + rng.below(11),
            1 + rng.below(28),
            rng.below(24),
            rng.below(60),
            rng.below(5000),
            countries[rng.below(8) as usize],
            rng.below(9999),
            rng.below(100),
            status[rng.below(4) as usize]
        );
    }
    s
}

fn main() {
    let root = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("uncmd-demo"));
    if root.exists() {
        fs::remove_dir_all(&root).expect("cannot remove the old demo folder");
    }
    let home = root.join("home").join("alex");
    let mut d = Demo { rng: Rng(42), now: SystemTime::now() };

    // ---- dot files ----
    d.text(home.join(".gitconfig"), "[user]\n\tname = Alex Developer\n\temail = alex@example.com\n[init]\n\tdefaultBranch = main\n[pull]\n\trebase = true\n", 200);
    d.text(home.join(".bashrc"), "export PATH=\"$HOME/.cargo/bin:$PATH\"\nalias gs='git status'\nalias ll='ls -la'\n", 400);
    d.text(home.join(".ssh/config"), "Host build-server\n    HostName build.example.com\n    User alex\n    IdentityFile ~/.ssh/id_ed25519\n", 150);
    d.text(home.join(".ssh/id_ed25519.pub"), "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDemoKeyOnlyForScreenshots alex@laptop\n", 150);
    d.text(home.join(".ssh/known_hosts"), "build.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleHostKey\n", 20);
    d.text(home.join(".cargo/config.toml"), "[build]\njobs = 8\n", 90);
    for h in [".ssh", ".cargo", ".gitconfig", ".bashrc"] {
        hide(&home.join(h));
    }

    // ---- Desktop, Documents ----
    d.text(home.join("Desktop/todo.md"), "# This week\n\n- [x] Review PR #482\n- [ ] Release v2.3.0\n- [ ] Update the onboarding docs\n", 1);
    d.text(home.join("Desktop/meeting-notes.txt"), "Sprint planning 2026-11-30\n\nAttendees: Alex, Sam, Priya\n- Ship the search rewrite\n- Fix flaky e2e tests\n", 2);
    d.binary(home.join("Documents/Architecture overview.pdf"), b"%PDF-1.7\n", 1_843_200, 60);
    d.binary(home.join("Documents/Q3 roadmap.docx"), b"PK\x03\x04", 48_311, 120);
    d.binary(home.join("Documents/Budget 2026.xlsx"), b"PK\x03\x04", 22_874, 45);
    d.binary(home.join("Documents/Onboarding.pptx"), b"PK\x03\x04", 3_211_776, 200);
    for (i, topic) in ["standup", "retro", "design-review", "1on1"].iter().enumerate() {
        d.text(home.join(format!("Documents/Meeting notes/2026-11-{:02}-{topic}.md", 3 + i * 7)), &format!("# {topic}\n\n- Notes go here\n"), 30);
    }
    d.text(home.join("Documents/Résumé — Alex.md"), "# Alex Developer\n\nSenior software engineer.\n", 500);

    // ---- Downloads ----
    d.binary(home.join("Downloads/node-v22.11.0-x64.msi"), b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1", 28_311_552, 40);
    d.binary(home.join("Downloads/VSCodeUserSetup-x64-1.96.0.exe"), b"MZ\x90\x00", 97_402_880, 25);
    d.binary(home.join("Downloads/rustup-init.exe"), b"MZ\x90\x00", 9_123_840, 70);
    d.binary(home.join("Downloads/report-final-v3.pdf"), b"%PDF-1.6\n", 412_118, 5);
    d.binary(home.join("Downloads/podcast-ep42.mp3"), b"ID3\x04\x00", 41_220_096, 12);
    d.binary(home.join("Downloads/demo-recording.mp4"), b"\x00\x00\x00\x18ftypmp42", 63_701_000, 8);
    let data = csv(400, &mut d.rng);
    d.text(home.join("Downloads/sales-export-2026-11.csv"), &data, 3);
    let pics: Vec<(&str, Vec<u8>)> = vec![
        ("photos/README.txt", b"Exported from the phone.\n".to_vec()),
        ("photos/notes.txt", b"Trip to the lake, November.\n".to_vec()),
    ];
    d.zip(home.join("Downloads/photos-export.zip"), &pics, 15);

    // ---- Pictures ----
    for _ in 0..6 {
        let (day, min, sec) = (1 + d.rng.below(28), d.rng.below(60), d.rng.below(60));
        d.picture(home.join(format!("Pictures/Screenshots/Screenshot 2026-11-{day:02} 09{min:02}{sec:02}.png")), 800, 500, 30);
    }
    for i in 0..8 {
        d.picture(home.join(format!("Pictures/Vacation 2026/IMG_{}.jpg", 4100 + i * 7)), 640, 480, 120);
    }
    d.picture(home.join("Pictures/wallpaper.png"), 960, 540, 400);

    // ---- projects ----
    let web = home.join("projects/acme-web");
    d.git(&web, "main");
    d.text(web.join("package.json"), r#"{
  "name": "acme-web",
  "version": "2.3.0",
  "private": true,
  "scripts": { "dev": "vite", "build": "tsc && vite build", "test": "vitest" },
  "dependencies": { "react": "^19.0.0", "react-dom": "^19.0.0" },
  "devDependencies": { "typescript": "^5.7.0", "vite": "^6.0.0", "vitest": "^2.1.0" }
}
"#, 6);
    d.text(web.join("tsconfig.json"), "{\n  \"compilerOptions\": { \"target\": \"ES2022\", \"jsx\": \"react-jsx\", \"strict\": true }\n}\n", 90);
    d.binary(web.join("package-lock.json"), b"{\n  \"name\": \"acme-web\",\n", 312_404, 6);
    d.text(web.join("README.md"), "# acme-web\n\nThe customer portal.\n\n```sh\nnpm install\nnpm run dev\n```\n", 20);
    d.text(web.join(".gitignore"), "node_modules/\ndist/\n.env\n", 300);
    d.text(web.join(".env.example"), "API_URL=https://api.example.com\n", 100);
    d.text(web.join(".github/workflows/ci.yml"), "name: CI\non: [push, pull_request]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - run: npm ci && npm test\n", 50);
    for (name, body) in [
        ("src/main.tsx", "import { createRoot } from 'react-dom/client';\nimport App from './App';\n\ncreateRoot(document.getElementById('root')!).render(<App />);\n"),
        ("src/App.tsx", "export default function App() {\n  return <h1>Acme</h1>;\n}\n"),
        ("src/components/Button.tsx", "export function Button(props: { label: string }) {\n  return <button>{props.label}</button>;\n}\n"),
        ("src/components/SearchBox.tsx", "export function SearchBox() {\n  return <input type=\"search\" />;\n}\n"),
        ("src/api/client.ts", "export async function get(path: string) {\n  return fetch(import.meta.env.API_URL + path);\n}\n"),
        ("src/styles/app.css", "body { font-family: system-ui; margin: 0; }\n"),
        ("tests/App.test.tsx", "import { test } from 'vitest';\ntest('renders', () => {});\n"),
    ] {
        d.text(web.join(name), body, 25);
    }
    d.picture(web.join("public/logo.png"), 256, 256, 200);
    d.binary(web.join("dist/assets/index-3f9a1c.js"), b"(function(){", 482_133, 4);
    for pkg in ["react", "react-dom", "lodash", "vite", "typescript"] {
        d.text(web.join(format!("node_modules/{pkg}/package.json")), &format!("{{ \"name\": \"{pkg}\" }}\n"), 6);
        let size = 20_000 + d.rng.below(400_000);
        d.binary(web.join(format!("node_modules/{pkg}/index.js")), b"'use strict';\n", size, 6);
    }

    let cli = home.join("projects/rust-cli");
    d.git(&cli, "feature/progress-bar");
    d.text(cli.join("Cargo.toml"), "[package]\nname = \"rust-cli\"\nversion = \"0.4.1\"\nedition = \"2021\"\n\n[dependencies]\nclap = { version = \"4\", features = [\"derive\"] }\n", 10);
    d.binary(cli.join("Cargo.lock"), b"# This file is automatically @generated by Cargo.\n", 38_220, 10);
    d.text(cli.join("src/main.rs"), "use clap::Parser;\n\n#[derive(Parser)]\nstruct Args { path: String }\n\nfn main() {\n    let args = Args::parse();\n    println!(\"{}\", args.path);\n}\n", 1);
    d.text(cli.join("src/lib.rs"), "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n", 9);
    d.text(cli.join("tests/cli.rs"), "#[test]\nfn runs() {}\n", 9);
    d.text(cli.join("README.md"), "# rust-cli\n\nA small command-line tool.\n", 40);
    d.binary(cli.join("target/debug/rust-cli.exe"), b"MZ\x90\x00", 4_812_288, 1);
    d.binary(cli.join("target/debug/rust-cli.pdb"), b"Microsoft C/C++ MSF 7.00\r\n", 6_299_648, 1);

    let ml = home.join("projects/ml-experiments");
    d.git(&ml, "main");
    d.text(ml.join("requirements.txt"), "numpy==2.1.3\npandas==2.2.3\ntorch==2.5.1\nscikit-learn==1.5.2\n", 60);
    d.text(ml.join("src/train.py"), "import pandas as pd\n\n\ndef main():\n    df = pd.read_csv('data/train.csv')\n    print(df.describe())\n\n\nif __name__ == '__main__':\n    main()\n", 7);
    d.text(ml.join("src/evaluate.py"), "def accuracy(pred, truth):\n    return (pred == truth).mean()\n", 7);
    d.text(ml.join("notebooks/exploration.ipynb"), "{\n \"cells\": [],\n \"metadata\": {},\n \"nbformat\": 4,\n \"nbformat_minor\": 5\n}\n", 14);
    let data = csv(3000, &mut d.rng);
    d.text(ml.join("data/train.csv"), &data, 30);
    d.binary(ml.join("models/model-v7.onnx"), b"\x08\x07\x12\x07pytorch", 21_495_808, 11);
    d.text(ml.join(".venv/pyvenv.cfg"), "home = C:\\Python313\nversion = 3.13.1\n", 60);

    let api = home.join("projects/dotnet-api");
    d.git(&api, "main");
    d.text(api.join("Api.sln"), "Microsoft Visual Studio Solution File, Format Version 12.00\n", 150);
    d.text(api.join("Api/Program.cs"), "var builder = WebApplication.CreateBuilder(args);\nvar app = builder.Build();\napp.MapGet(\"/\", () => \"Hello\");\napp.Run();\n", 18);
    d.text(api.join("Api/appsettings.json"), "{\n  \"Logging\": { \"LogLevel\": { \"Default\": \"Information\" } }\n}\n", 40);
    d.binary(api.join("Api/bin/Debug/net9.0/Api.dll"), b"MZ\x90\x00", 18_944, 18);

    let infra = home.join("projects/infra");
    d.git(&infra, "main");
    d.text(infra.join("docker-compose.yml"), "services:\n  web:\n    build: .\n    ports: [\"8080:80\"]\n  db:\n    image: postgres:17\n", 33);
    d.text(infra.join("Dockerfile"), "FROM node:22-alpine\nWORKDIR /app\nCOPY . .\nRUN npm ci && npm run build\nCMD [\"node\", \"server.js\"]\n", 33);
    d.text(infra.join("terraform/main.tf"), "provider \"aws\" {\n  region = \"eu-central-1\"\n}\n", 75);
    d.text(infra.join("k8s/deployment.yaml"), "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: acme-web\n", 75);

    // ---- settings for uncmd ----
    let conf = root.join("uncmd-settings.conf");
    let s = format!(
        "version=2\npanel0.dir={}\npanel1.dir={}\nfavorite={}\nfavorite={}\nfavorite={}\nbutton=notepad.exe\nbutton.label=Notepad\nbutton.params=%S\n",
        web.display(),
        home.join("Downloads").display(),
        home.join("projects").display(),
        home.join("Pictures").display(),
        home.join("Documents").display(),
    );
    fs::write(&conf, s).unwrap();

    println!("Demo file system: {}", home.display());
    println!("Start uncmd with its own settings (yours stay untouched):");
    if cfg!(windows) {
        println!("  $env:UNCMD_CONFIG = \"{}\"; uncmd.exe", conf.display());
    } else {
        println!("  UNCMD_CONFIG=\"{}\" uncmd", conf.display());
    }
}
