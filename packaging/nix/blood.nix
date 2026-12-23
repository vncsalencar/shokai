# The Blood compiler, from its own release, and the C compiler it drives.
{
  lib,
  stdenv,
  fetchurl,
  buildFHSEnv,
  runCommand,
  runtimeShell,
  glibc,
  linuxHeaders,
  clang_22,
  wayland,
  libxkbcommon,
  libxcb,
  wgpu-native,
  harfbuzz,
  fontconfig,
  freetype,
  dbus,
  openssl,
  sqlite,
  duckdb,
}:

let
  # Everything the app links.
  libs = [
    wayland
    libxkbcommon
    libxcb
    wgpu-native
    harfbuzz
    fontconfig
    freetype
    dbus
    openssl
    sqlite
    duckdb
  ];

  gcc = stdenv.cc.cc;
  gccLib = "${gcc}/lib/gcc/${stdenv.hostPlatform.config}/${gcc.version}";
  flags = lib.concatStringsSep " " (
    [
      "-nostdlibinc"
      "-DUI_LINUX_HAS_WGPU=1"
      "-B${glibc}/lib"
      "-L${glibc}/lib"
      "-B${gccLib}"
      "-L${gccLib}"
      "-L${lib.getLib gcc}/lib"
      "-Wl,-dynamic-linker,${stdenv.cc.bintools.dynamicLinker}"
      "-Wl,-rpath,${glibc}/lib"
      "-Wl,-rpath,${lib.getLib gcc}/lib"
    ]
    ++ map (p: "-L${lib.getLib p}/lib -Wl,-rpath,${lib.getLib p}/lib") libs
  );
  version = "0.0.19";
  release = stdenv.mkDerivation {
    pname = "blood-release";
    inherit version;
    src = fetchurl {
      url = "https://github.com/anomalyco/blood/releases/download/v${version}/blood-${version}-linux-x86_64.tar.gz";
      hash = "sha256-HtnBoi8mpd4EkBoM0qxOXchvx03BFRIx0wzAH4ihucg=";
    };
    sourceRoot = ".";
    dontConfigure = true;
    dontBuild = true;
    dontFixup = true;
    # The compiler finds std-store beside itself, so the release stays in one piece.
    installPhase = ''
      runHook preInstall
      rm -f env-vars
      mkdir -p $out
      cp -r . $out/
      runHook postInstall
    '';
    meta = {
      description = "Compiler for the Blood language";
      homepage = "https://blood-lang.org";
      license = lib.licenses.mit;
      sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
      platforms = [ "x86_64-linux" ];
      mainProgram = "blood";
    };
  };
in
{
  inherit libs;

  # The compiler reads its own bytes and refuses a standard library built by any other, so it can't
  # be given Nix's loader with patchelf: it runs where /lib64 has one instead.
  blood = buildFHSEnv {
    pname = "blood";
    inherit version;
    targetPkgs = _: [ ];
    runScript = "${release}/blood";
    meta = release.meta;
  };

  # Blood only lets a package read headers under the compiler's own prefix, so this puts clang and
  # real copies of the headers in one.
  cc = runCommand "blood-cc" { } ''
    mkdir -p $out/bin $out/include $out/lib/clang
    for d in ${glibc.dev} ${linuxHeaders} ${lib.concatMapStringsSep " " (p: "${lib.getDev p}") libs}; do
      if [ -d $d/include ]; then cp -rLf --no-preserve=mode $d/include/. $out/include/; fi
    done
    cp -rL --no-preserve=mode ${dbus.lib}/lib/dbus-1.0/include/. $out/include/dbus-1.0/
    cp -rL --no-preserve=mode ${lib.getLib clang_22.cc}/lib/clang/22 $out/lib/clang/22
    {
      echo '#!${runtimeShell}'
      echo "exec ${lib.getBin clang_22.cc}/bin/clang -resource-dir $out/lib/clang/22 -isystem $out/include -isystem $out/include/freetype2 -isystem $out/include/harfbuzz -isystem $out/include/dbus-1.0 ${flags} -Wno-unused-command-line-argument \"\$@\""
    } > $out/bin/clang
    chmod +x $out/bin/clang
  '';
}
