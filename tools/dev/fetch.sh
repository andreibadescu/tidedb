#!/bin/sh
# Download the pinned tool releases for this architecture and verify each SHA-256.
# Every release was at least 7 days old when pinned. Tokrim is left out until one of its
# releases is (on 2026-12-15 the oldest was 5 days old).
set -eu
case $(dpkg --print-architecture) in
    arm64)
        trivy=ARM64
        trivy_sum=fd74c0251b136a68532f1cdbe38c3a52c2da1b4f11b0b81f643babfbc36ca595
        rtk=aarch64-unknown-linux-musl
        rtk_sum=82c3f2e3e60dc11f7e2c55656ca262fd52108ebe521f5cd3cae90c6a17691dc9
        hadolint=arm64
        hadolint_sum=1456de767eff1cdd566a4a2f73d600f98d9f7af7e010212de98b40a02e02802e
        node=arm64
        node_sum=99064162db575e6a4cf77a6c34ea278b41d535808078766ec6ebd833915e872b
        helm=arm64
        helm_sum=df31cb61680ef728f82c770e5280dd565617bee6b039d37e85c677288be4bbb0
        actionlint=arm64
        actionlint_sum=325e971b6ba9bfa504672e29be93c24981eeb1c07576d730e9f7c8805afff0c6
        deny=aarch64-unknown-linux-musl
        deny_sum=7058ed596d0c395c793f8b9da2a5f9c1701bcf80988bead0e3774b30fc15b68d ;;
    amd64)
        trivy=64bit
        trivy_sum=c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6
        rtk=x86_64-unknown-linux-musl
        rtk_sum=cdef84131115926a1a9c42aa4ec24cdadfac430d757f90424d3c07876aa83163
        hadolint=x86_64
        hadolint_sum=a61d39d96e6567f80066a978f37374116392ebae7024f1e09130eb1c96402244
        node=x64
        node_sum=9d71dc178e15eb59247e7acfc863b1ad501d0c8feffbec81ff775d43cfb0e8f1
        helm=amd64
        helm_sum=d1c0278d46beab79582d7e50f5b3dc206944ba8e577cde618513fd07daa53983
        actionlint=amd64
        actionlint_sum=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
        deny=x86_64-unknown-linux-musl
        deny_sum=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c ;;
    *) echo 'Unsupported architecture' >&2; exit 1 ;;
esac

get() {
    curl -fsSL --proto '=https' --tlsv1.2 -o "$1" "$2"
    printf '%s  %s\n' "$3" "$1" | sha256sum -c --quiet -
}

mkdir -p /out/bin /out/node
cd /tmp
get trivy.tgz "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-$trivy.tar.gz" "$trivy_sum"
tar -xzf trivy.tgz -C /out/bin trivy
get rtk.tgz "https://github.com/rtk-ai/rtk/releases/download/v1.3.0/rtk-$rtk.tar.gz" "$rtk_sum"
tar -xzf rtk.tgz -C /out/bin rtk
get /out/bin/hadolint "https://github.com/hadolint/hadolint/releases/download/v2.16.1/hadolint-linux-$hadolint" "$hadolint_sum"
chmod 0755 /out/bin/hadolint
get node.txz "https://nodejs.org/dist/v26.14.0/node-v26.14.0-linux-$node.tar.xz" "$node_sum"
tar -xJf node.txz --strip-components=1 -C /out/node
# The same Helm release as the CI workflow (HELM_VERSION in .github/workflows/ci.yml).
get helm.tgz "https://get.helm.sh/helm-v4.3.2-linux-$helm.tar.gz" "$helm_sum"
tar -xzf helm.tgz --strip-components=1 -C /out/bin "linux-$helm/helm"
get actionlint.tgz "https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_$actionlint.tar.gz" "$actionlint_sum"
tar -xzf actionlint.tgz -C /out/bin actionlint
# The same cargo-deny release as the CI workflow (CARGO_DENY_VERSION in .github/workflows/ci.yml).
get deny.tgz "https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-$deny.tar.gz" "$deny_sum"
tar -xzf deny.tgz --strip-components=1 -C /out/bin "cargo-deny-0.22.3-$deny/cargo-deny"
