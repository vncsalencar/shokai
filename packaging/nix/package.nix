{
  lib,
  stdenv,
  callPackage,
  lld_22,
  llvm_22,
  patchelf,
  vulkan-loader,
  src,
  version ? "0-unstable",
}:

let
  toolchain = callPackage ./blood.nix { };
in
stdenv.mkDerivation {
  pname = "shokai";
  inherit src version;

  nativeBuildInputs = [
    toolchain.blood
    lld_22
    llvm_22
    patchelf
  ];
  hardeningDisable = [ "all" ];
  env.BLOOD_CC = "${toolchain.cc}/bin/clang";

  buildPhase = ''
    runHook preBuild
    export HOME=$TMPDIR
    bash scripts/build-release.sh shokai
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    install -Dm755 shokai $out/bin/shokai
    install -Dm644 packaging/linux/shokai.desktop $out/share/applications/shokai.desktop
    install -Dm644 packaging/linux/shokai.png $out/share/icons/hicolor/1024x1024/apps/shokai.png
    runHook postInstall
  '';

  # Most libraries are only loaded when something needs them, so the fixup, which sees no use of
  # them, takes their folders off the rpath.
  postFixup = ''
    patchelf --add-rpath ${lib.makeLibraryPath (toolchain.libs ++ [ vulkan-loader ])} $out/bin/shokai
  '';

  passthru = { inherit toolchain; };

  meta = {
    description = "A fast, native database client with a command line and an MCP server";
    homepage = "https://github.com/vncsalencar/shokai";
    license = lib.licenses.mit;
    mainProgram = "shokai";
    # Blood is released for other machines too, but this has only been built on this one.
    platforms = [ "x86_64-linux" ];
  };
}
