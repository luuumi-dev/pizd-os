# ADR-0001: Начальный бутстрап ядра (Multiboot1 -> Long Mode, staticlib Rust)

- **Статус:** Принято (временно для Этапа 0–1)
- **Контекст:** На хосте установлен системный Arch `rustc 1.100.0` без `rustup` и без target-sysroot `x86_64-unknown-none`. Доступны `x86_64-unknown-linux-gnu` (`libcore`), `nasm`, `ld`, `objcopy`, `qemu-system-x86_64`.
- **Решение:** Собираем ядро как `#![no_std]` `staticlib` под `x86_64` с `panic=abort`, `code-model=kernel` и линкуем со стартовым стабом `arch/x86_64/boot.asm`, который включает 64-bit Long Mode и SSE/FXSR, после чего конвертируем ELF64 -> ELF32 (`objcopy`) для прямого запуска через `qemu-system-x86_64 -kernel`.
- **Последствия:**
  - Плюс: нулевые внешние зависимости, быстрая итерация в QEMU без сборки ISO.
  - Минус / ограничение: `libcore` собран под `x86_64-unknown-linux-gnu` с SSE2, поэтому SSE обязан быть включён в `CR0`/`CR4`; Multiboot1 `-kernel` не работает на реальном UEFI-железе.
- **Условие замены:** На Этапе 4 (подготовка к реальному железу) заменяется на UEFI-загрузчик (или Limine/собственный UEFI stub) и чистый bare-metal target (`x86_64-unknown-none` / custom target JSON).
