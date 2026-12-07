# WordCraft Android

Adaptação independente do WordCraft para Android, baseada em uma cópia da branch `main` do [projeto original](https://github.com/storytold/wordcraft). O commit de origem da cópia local é desconhecido. A versão de referência do aplicativo é a **0.18.1**, validada para uso pessoal em 2 de dezembro de 2026.

O aplicativo combina o editor Rust e egui com uma camada Kotlin para integração com o Android. A publicação reúne o código-fonte e as instruções de compilação. Uma compilação a partir desta cópia usa as fontes do sistema e as alternativas abertas do projeto. A aparência e a paginação podem variar em relação ao APK pessoal.

## Histórico das correções Android

- **Salvar e reabrir DOCX.** O aplicativo registra a versão inicial do arquivo de trabalho e prepara a abertura em um arquivo temporário para reduzir o risco de sobrescrever o documento original. Quatro cenários de sincronização passaram em testes simulados, e o fluxo de reabrir e salvar foi validado no uso pessoal.
- **Toque e Gboard.** O editor distingue toques de arrastos, inclusive quando o movimento cruza o limite ao soltar o dedo. Isso evita que a rolagem acione o teclado. Os testes no emulador cobriram rolar, ocultar e reabrir o Gboard.
- **Teclado físico e área de transferência.** Ctrl+C e Ctrl+V foram validados no uso pessoal. A integração processa cada atualização recebida da área de transferência uma vez.
- **Digitação rápida e colagens grandes.** Uma fila em memória substituiu a fila de arquivos usada pelo teclado virtual. O teste em rajada reproduziu a reordenação na compilação anterior e passou após o ajuste.

A montagem local anterior produziu um APK de depuração com bibliotecas `arm64-v8a` e `x86_64`. A validação de toque, mouse e teclado cobre os fluxos descritos acima. A versão do Gboard e o modelo do dispositivo pessoal não foram registrados. A seleção de intervalos na impressão ainda precisa de verificação.

## Compilação

Use Rust 1.95 ou superior, `cargo-ndk`, JDK 17, Gradle 8.10.2, Android SDK 35, Build Tools 35.0.0 e NDK 27.x. O app exige Android 8.0 (API 26) ou superior. Configure o SDK e o NDK conforme o [guia de arquitetura Android](docs/android.md).

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk --locked
cargo ndk -t arm64-v8a -t x86_64 -P 26 -o apps/wordcraft-android/android/app/src/main/jniLibs build --release -p wordcraft-android
gradle -p apps/wordcraft-android/android assembleDebug "-PwordcraftAbis=arm64-v8a,x86_64"
```

O APK de depuração é gerado em `apps/wordcraft-android/android/app/build/outputs/apk/debug/app-debug.apk`. Para compilações com traduções, consulte a referência em [craft-i18n.rev](craft-i18n.rev).

## Créditos e licenças

Baseado no WordCraft, desenvolvido pela equipe ArtCraft e pelos colaboradores do projeto original. O código segue as licenças [MIT](LICENSE-MIT) ou [Apache 2.0](LICENSE-APACHE). Os avisos e as licenças de recursos de terceiros estão em [NOTICE](NOTICE) e [ATTRIBUTION.md](ATTRIBUTION.md).
