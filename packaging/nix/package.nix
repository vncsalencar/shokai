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

  # wgpu opens the Vulkan loader by name when the first window opens, and does not look on this
  # binary's rpath for it. Once the binary itself needs the library, that name is already loaded.
  postFixup = ''
    patchelf --add-needed libvulkan.so.1 --add-rpath ${lib.makeLibraryPath [ vulkan-loader ]} $out/bin/shokai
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
