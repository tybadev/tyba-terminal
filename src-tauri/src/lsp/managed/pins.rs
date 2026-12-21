use super::registry::Platform;
use super::registry::{Archive, NpmPin, Pin, PlatformPin};

pub(super) static NODE_RUNTIME: &[PlatformPin] = &[
    PlatformPin {
        platform: Platform::LinuxX86_64,
        pin: Pin {
            version: "26.15.1",
            url: "https://nodejs.org/dist/v26.15.1/node-v26.15.1-linux-x64.tar.gz",
            sha256: "1866b4e5a0116e006cdffd40c32980429760613406df18fa5e8900efd0a662cd",
            size: 64168271,
            archive: Archive::TarGz,
            member: "bin/node",
        },
    },
    PlatformPin {
        platform: Platform::LinuxAarch64,
        pin: Pin {
            version: "26.15.1",
            url: "https://nodejs.org/dist/v26.15.1/node-v26.15.1-linux-arm64.tar.gz",
            sha256: "445cbe20f8dd106dabd470c81bcb0f7758684dac81dc2b68dffcb8af6de927b5",
            size: 63387939,
            archive: Archive::TarGz,
            member: "bin/node",
        },
    },
    PlatformPin {
        platform: Platform::MacosAarch64,
        pin: Pin {
            version: "26.15.1",
            url: "https://nodejs.org/dist/v26.15.1/node-v26.15.1-darwin-arm64.tar.gz",
            sha256: "61736b6519adcc3142aba5a7cffe0763cd750f96b58a27ea4c95f109d9fe6515",
            size: 58495756,
            archive: Archive::TarGz,
            member: "bin/node",
        },
    },
    PlatformPin {
        platform: Platform::MacosX86_64,
        pin: Pin {
            version: "26.15.1",
            url: "https://nodejs.org/dist/v26.15.1/node-v26.15.1-darwin-x64.tar.gz",
            sha256: "e03baed9ebdf74d98987bff133984d3546458ace517fe6669c6e995ff0c61a32",
            size: 60010689,
            archive: Archive::TarGz,
            member: "bin/node",
        },
    },
];

pub(super) static RUST_ANALYZER: &[PlatformPin] = &[
    PlatformPin { platform: Platform::LinuxX86_64, pin: Pin { version: "2026-12-21", url: "https://github.com/rust-lang/rust-analyzer/releases/download/2026-12-21/rust-analyzer-x86_64-unknown-linux-gnu.gz", sha256: "bd94a6cf8f3487179a19b5d3f398670ea21054b0e27c75ca69fae6f2dbd6c84c", size: 15782390, archive: Archive::Gzip, member: "rust-analyzer" } },
    PlatformPin { platform: Platform::LinuxAarch64, pin: Pin { version: "2026-12-21", url: "https://github.com/rust-lang/rust-analyzer/releases/download/2026-12-21/rust-analyzer-aarch64-unknown-linux-gnu.gz", sha256: "4f541d0f7a0d2960bceb84429d4bf572ae50bc5aca9dc05034cb5529e3ab257d", size: 15277638, archive: Archive::Gzip, member: "rust-analyzer" } },
    PlatformPin { platform: Platform::MacosAarch64, pin: Pin { version: "2026-12-21", url: "https://github.com/rust-lang/rust-analyzer/releases/download/2026-12-21/rust-analyzer-aarch64-apple-darwin.gz", sha256: "eb71f5344cb3ab3c91ebd392390388d829c82fe2629a421871cc7247534aad7d", size: 14555362, archive: Archive::Gzip, member: "rust-analyzer" } },
    PlatformPin { platform: Platform::MacosX86_64, pin: Pin { version: "2026-12-21", url: "https://github.com/rust-lang/rust-analyzer/releases/download/2026-12-21/rust-analyzer-x86_64-apple-darwin.gz", sha256: "fab6a5fbfcfd6acfd5367de920f25b2cc48a2be6fb20eb3e6a15afdd1db04bd1", size: 15263093, archive: Archive::Gzip, member: "rust-analyzer" } },
];

pub(super) static TAPLO: &[PlatformPin] = &[
    PlatformPin {
        platform: Platform::LinuxX86_64,
        pin: Pin {
            version: "0.10.0",
            url: "https://github.com/tamasfe/taplo/releases/download/0.10.0/taplo-linux-x86_64.gz",
            sha256: "8fe196b894ccf9072f98d4e1013a180306e17d244830b03986ee5e8eabeb6156",
            size: 5116068,
            archive: Archive::Gzip,
            member: "taplo",
        },
    },
    PlatformPin {
        platform: Platform::LinuxAarch64,
        pin: Pin {
            version: "0.10.0",
            url: "https://github.com/tamasfe/taplo/releases/download/0.10.0/taplo-linux-aarch64.gz",
            sha256: "033681d01eec8376c3fd38fa3703c79316f5e14bb013d859943b60a07bccdcc3",
            size: 4631779,
            archive: Archive::Gzip,
            member: "taplo",
        },
    },
    PlatformPin {
        platform: Platform::MacosAarch64,
        pin: Pin {
            version: "0.10.0",
            url:
                "https://github.com/tamasfe/taplo/releases/download/0.10.0/taplo-darwin-aarch64.gz",
            sha256: "713734314c3e71894b9e77513c5349835eefbd52908445a0d73b0c7dc469347d",
            size: 4616415,
            archive: Archive::Gzip,
            member: "taplo",
        },
    },
    PlatformPin {
        platform: Platform::MacosX86_64,
        pin: Pin {
            version: "0.10.0",
            url: "https://github.com/tamasfe/taplo/releases/download/0.10.0/taplo-darwin-x86_64.gz",
            sha256: "898122cde3a0b1cd1cbc2d52d3624f23338218c91b5ddb71518236a4c2c10ef2",
            size: 4921954,
            archive: Archive::Gzip,
            member: "taplo",
        },
    },
];

pub(super) static MARKSMAN: &[PlatformPin] = &[
    PlatformPin { platform: Platform::LinuxX86_64, pin: Pin { version: "2026-12-18", url: "https://github.com/artempyanykh/marksman/releases/download/2026-12-18/marksman-linux-x64", sha256: "17fefa47545f798cea8b92fe28a4a1e12c9bde016035c0f040a9cca363ca2f84", size: 22889635, archive: Archive::Raw, member: "marksman" } },
    PlatformPin { platform: Platform::LinuxAarch64, pin: Pin { version: "2026-12-18", url: "https://github.com/artempyanykh/marksman/releases/download/2026-12-18/marksman-linux-arm64", sha256: "63ee15f8e766cdc1dc9546a15755077af7adf02b46777eb3b579e9ad1b79e7d0", size: 22221245, archive: Archive::Raw, member: "marksman" } },
    PlatformPin { platform: Platform::MacosAarch64, pin: Pin { version: "2026-12-18", url: "https://github.com/artempyanykh/marksman/releases/download/2026-12-18/marksman-macos", sha256: "d4ac666180fa1489ac2a9018e0a767cea07805c0ffcb45890477abb4db66b7ab", size: 43852249, archive: Archive::Raw, member: "marksman" } },
    PlatformPin { platform: Platform::MacosX86_64, pin: Pin { version: "2026-12-18", url: "https://github.com/artempyanykh/marksman/releases/download/2026-12-18/marksman-macos", sha256: "d4ac666180fa1489ac2a9018e0a767cea07805c0ffcb45890477abb4db66b7ab", size: 43852249, archive: Archive::Raw, member: "marksman" } },
];

pub(super) static TERRAFORM_LS: &[PlatformPin] = &[
    PlatformPin { platform: Platform::LinuxX86_64, pin: Pin { version: "0.39.1", url: "https://releases.hashicorp.com/terraform-ls/0.39.1/terraform-ls_0.39.1_linux_amd64.zip", sha256: "fe2a158e4a1a8ec8047dae9e06c439b468412aa579929ba28b2e1258cedef9c0", size: 34430497, archive: Archive::Zip, member: "terraform-ls" } },
    PlatformPin { platform: Platform::LinuxAarch64, pin: Pin { version: "0.39.1", url: "https://releases.hashicorp.com/terraform-ls/0.39.1/terraform-ls_0.39.1_linux_arm64.zip", sha256: "a72a6d9f72580cfc30cc06d3c973fd5f55790f62e3ddb195998435070d9af36d", size: 33677998, archive: Archive::Zip, member: "terraform-ls" } },
    PlatformPin { platform: Platform::MacosAarch64, pin: Pin { version: "0.39.1", url: "https://releases.hashicorp.com/terraform-ls/0.39.1/terraform-ls_0.39.1_darwin_arm64.zip", sha256: "07748aa989fc3b9f6e4538ff83bc2e607ebc20c7587ce6556ae555d631e70b1b", size: 34111708, archive: Archive::Zip, member: "terraform-ls" } },
    PlatformPin { platform: Platform::MacosX86_64, pin: Pin { version: "0.39.1", url: "https://releases.hashicorp.com/terraform-ls/0.39.1/terraform-ls_0.39.1_darwin_amd64.zip", sha256: "25814afdbec9163de4ad8db58960195b9fc65ddc5405a5df7163bbdbd08b5325", size: 34858367, archive: Archive::Zip, member: "terraform-ls" } },
];

pub(super) static CLOJURE_LSP: &[PlatformPin] = &[
    PlatformPin { platform: Platform::LinuxX86_64, pin: Pin { version: "2026.10.15-11.42.38", url: "https://github.com/clojure-lsp/clojure-lsp/releases/download/2026.10.15-11.42.38/clojure-lsp-native-linux-amd64.zip", sha256: "d68acf630465cec9d3685fd958f914d9228d90a07222edd301f1a4740b8e8b76", size: 35809024, archive: Archive::Zip, member: "clojure-lsp" } },
    PlatformPin { platform: Platform::LinuxAarch64, pin: Pin { version: "2026.10.15-11.42.38", url: "https://github.com/clojure-lsp/clojure-lsp/releases/download/2026.10.15-11.42.38/clojure-lsp-native-linux-aarch64.zip", sha256: "232ac0cd191070a3b7b5532135ec9f97217b82324de7e97da0b1bf81353a3c94", size: 43862001, archive: Archive::Zip, member: "clojure-lsp" } },
    PlatformPin { platform: Platform::MacosAarch64, pin: Pin { version: "2026.10.15-11.42.38", url: "https://github.com/clojure-lsp/clojure-lsp/releases/download/2026.10.15-11.42.38/clojure-lsp-native-macos-aarch64.zip", sha256: "84df57e51e27f4ecf20d0cd65aab3296e2ebf28dbaacca4fe216b6cf20485716", size: 40872630, archive: Archive::Zip, member: "clojure-lsp" } },
    PlatformPin { platform: Platform::MacosX86_64, pin: Pin { version: "2026.10.15-11.42.38", url: "https://github.com/clojure-lsp/clojure-lsp/releases/download/2026.10.15-11.42.38/clojure-lsp-native-macos-amd64.zip", sha256: "468c261b48a7276c79cb92a82ddfce5474bc563ba6673df30cabf17a7f239ef3", size: 39954677, archive: Archive::Zip, member: "clojure-lsp" } },
];

pub(super) static TYPESCRIPT_LANGUAGE_SERVER: &[NpmPin] = &[
    NpmPin { package: "typescript-language-server", pin: Pin { version: "6.1.0", url: "https://registry.npmjs.org/typescript-language-server/-/typescript-language-server-6.1.0.tgz", sha256: "7e32f3958f4ce9f6e5d7169dd091602456896d2768a62a32b5abc62ea51767b0", size: 523059, archive: Archive::TarGz, member: "" } },
    NpmPin { package: "typescript", pin: Pin { version: "5.9.3", url: "https://registry.npmjs.org/typescript/-/typescript-5.9.3.tgz", sha256: "10e108c9cf7d5f2879053dff18515fb405abf2ccef63eaaf017d9c571687a1d3", size: 4377468, archive: Archive::TarGz, member: "" } },
];

pub(super) static PYRIGHT: &[NpmPin] = &[NpmPin {
    package: "pyright",
    pin: Pin {
        version: "1.1.414",
        url: "https://registry.npmjs.org/pyright/-/pyright-1.1.414.tgz",
        sha256: "bf5f473f6167c0d14175492c3263d783b4489a6956e1c06c18e15228e3a3fa42",
        size: 4226827,
        archive: Archive::TarGz,
        member: "",
    },
}];
