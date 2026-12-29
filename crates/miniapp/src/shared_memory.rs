//! Memória linear WASM **compartilhada** (threads-spec): um único
//! `mmap` aliado simultaneamente como memória linear de N instâncias
//! JIT (em threads distintas) e como `SharedArrayBuffer` do Boa
//! (`from_external`, patch em `vendor/boa_engine`), de modo que
//! WASM, JS `Atomics.*`/typed arrays e o host observam os mesmos
//! bytes e o mesmo futex (registry único do Boa, keyed por endereço
//! absoluto — `wait`/`notify` WASM acordam e são acordados por
//! `Atomics.wait`/`notify` JS).
//!
//! Layout: reserva virtual `mmap(PROT_NONE)` de
//! `maximum_bytes + guard page`, commit por `mprotect` no grow
//! (base nunca move). O comprimento atual vive num
//! `Arc<AtomicUsize>` **compartilhado com o SAB**: grow WASM, grow
//! JS (`SharedArrayBuffer.prototype.grow`) e `byteLength` leem/
//! publicam a mesma célula, sempre monotonicamente (CAS), sempre
//! commitando as páginas **antes** de publicar o novo comprimento —
//! quem observa o comprimento novo já pode acessar os bytes (que
//! nascem zerados: páginas nunca commitadas de um mmap anônimo, e
//! o comprimento nunca regride, logo nenhum byte além do
//! comprimento atual foi escrito antes).
//!
//! Posse: [`SharedMemory`] é usado via `Arc<SharedMemory>` (clone
//! barato do `Arc` nas APIs da frente de integração). O core do
//! mmap (`MmapCore`) é um `Arc` separado entregue ao SAB como
//! `owner`: clones JS do buffer mantêm o mapeamento vivo mesmo se
//! todas as instâncias WASM morrerem, sem ciclo de `Arc` (o core
//! não aponta de volta p/ `SharedMemory` nem p/ o SAB).

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use boa_engine::builtins::array_buffer::SharedArrayBuffer;
use boa_engine::object::builtins::SharedWaitResult;

use crate::wasm_jit::PAGE_BYTES;

/// Teto de páginas de memória 32-bit (4 GiB).
const MAX_PAGES_32: u64 = 65_536;

/// Core do mapeamento: dono do `mmap`, `munmap` no drop. Separado
/// de [`SharedMemory`] p/ ser o `owner` do SAB externo sem ciclo.
struct MmapCore {
    base: *mut u8,
    /// Reserva total (maximum + guard page).
    reserve_len: usize,
}

// SAFETY: `base` é um mmap próprio, nunca realocado; acesso
// concorrente aos bytes é a semântica declarada da memória
// compartilhada (atômicos WASM/JS + acessos regulares WASM, como
// na spec de threads). O `munmap` só roda quando o último dono
// (instâncias + clones do SAB) some.
unsafe impl Send for MmapCore {}
// SAFETY: idem `Send` — só métodos `&self` de commit (mprotect
// idempotente) e leitura do ponteiro.
unsafe impl Sync for MmapCore {}

impl MmapCore {
    /// Commita `[base, base+len)` como RW. Idempotente e monotônico
    /// (pode ser chamado p/ comprimento que perde corrida de grow,
    /// e mais de uma vez p/ o mesmo comprimento — contrato do
    /// `on_grow` do Boa). `len` é sempre ≤ maximum ≤ reserva.
    fn commit(&self, len: usize) -> bool {
        if len == 0 {
            return true;
        }
        // SAFETY: faixa dentro da reserva PROT_NONE deste core.
        let rc = unsafe {
            libc::mprotect(
                self.base as *mut libc::c_void,
                len,
                libc::PROT_READ | libc::PROT_WRITE,
            )
        };
        rc == 0
    }
}

impl Drop for MmapCore {
    fn drop(&mut self) {
        if !self.base.is_null() {
            // SAFETY: base/reserve_len do mmap em `SharedMemory::new`.
            unsafe {
                libc::munmap(self.base as *mut libc::c_void, self.reserve_len);
            }
        }
    }
}

/// Memória linear compartilhada (ver doc do módulo). Sempre atrás
/// de `Arc` nas APIs (`Arc<SharedMemory>`).
pub struct SharedMemory {
    core: Arc<MmapCore>,
    /// Comprimento atual em bytes — a **mesma** célula do SAB.
    len: Arc<AtomicUsize>,
    maximum_pages: u64,
    memory64: bool,
    sab: SharedArrayBuffer,
}

// SAFETY: todos os campos são Send+Sync (`Arc<MmapCore>` com impls
// acima, `Arc<AtomicUsize>`, SAB Send+Sync por contrato do Boa);
// os bytes são acessados concorrentemente por desenho (threads).
unsafe impl Send for SharedMemory {}
// SAFETY: idem.
unsafe impl Sync for SharedMemory {}

impl SharedMemory {
    /// Cria a memória compartilhada: reserva `maximum` + guard,
    /// commita `initial`, e cria o SAB externo sobre o mesmo mmap
    /// (mesma célula de comprimento; `on_grow` commita via
    /// `mprotect` antes de o Boa publicar o novo comprimento).
    ///
    /// `maximum_pages` é obrigatório (spec: memória shared exige
    /// maximum), deve ser ≥ `initial_pages`, ≤ 65.536 se
    /// `!memory64`, e `maximum_bytes ≤ max_bytes` (cap do host).
    pub(crate) fn new(
        initial_pages: u64,
        maximum_pages: u64,
        memory64: bool,
        max_bytes: usize,
    ) -> Result<Arc<Self>, String> {
        if initial_pages > maximum_pages {
            return Err(format!(
                "memória shared: initial {initial_pages} > maximum {maximum_pages} páginas"
            ));
        }
        if !memory64 && maximum_pages > MAX_PAGES_32 {
            return Err(format!(
                "memória shared 32-bit: maximum {maximum_pages} > {MAX_PAGES_32} páginas"
            ));
        }
        let maximum_bytes = maximum_pages
            .checked_mul(PAGE_BYTES)
            .ok_or_else(|| "memória shared: maximum fora de faixa".to_string())?;
        if maximum_bytes > max_bytes as u64 {
            return Err(format!(
                "memória shared: maximum {maximum_bytes} bytes acima do cap {max_bytes}"
            ));
        }
        let maximum_bytes = maximum_bytes as usize;
        let initial_bytes = (initial_pages * PAGE_BYTES) as usize;
        let reserve_len = maximum_bytes.saturating_add(page_size());
        // SAFETY: reserva PROT_NONE + guard page; commit abaixo.
        // maximum 0 ainda reserva a guard (base válida e alinhada
        // p/ o SAB externo, que exige ptr não-nulo/alinhado).
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                reserve_len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err("memória shared: mmap da reserva falhou".to_string());
        }
        let core = Arc::new(MmapCore {
            base: base as *mut u8,
            reserve_len,
        });
        if !core.commit(initial_bytes) {
            // Drop do core faz o munmap.
            return Err("memória shared: mprotect inicial falhou".to_string());
        }
        let len = Arc::new(AtomicUsize::new(initial_bytes));
        let on_grow_core = Arc::clone(&core);
        let on_grow: Arc<dyn Fn(usize) + Send + Sync> = Arc::new(move |new_len: usize| {
            // Assinatura infalível do contrato Boa: falha de commit
            // é exaustão de recurso do SO; publicar comprimento sem
            // commit viraria SIGSEGV em acesso JS/WASM, então panic
            // declarado (contido pelos catch_unwind da integração)
            // é o desfecho honesto. O grow WASM (`grow` abaixo)
            // commita por conta própria e devolve `None` limpo.
            assert!(
                on_grow_core.commit(new_len),
                "memória shared: mprotect de grow (JS) falhou p/ {new_len} bytes"
            );
        });
        let owner: Arc<dyn Any + Send + Sync> = core.clone();
        // SAFETY: base é mmap alinhado a página (≥ u64), válido por
        // maximum_bytes enquanto `owner` (o core) viver — e o SAB
        // mantém o owner vivo em todo clone. Comprimento inicial
        // ≤ maximum e só cresce monotonicamente (CAS aqui e no
        // Boa). Bytes além do comprimento só são tocados após grow
        // publicar, e `on_grow` commita antes da publicação.
        let sab = unsafe {
            SharedArrayBuffer::from_external(
                core.base,
                maximum_bytes,
                Arc::clone(&len),
                owner,
                Some(on_grow),
            )
        };
        Ok(Arc::new(Self {
            core,
            len,
            maximum_pages,
            memory64,
            sab,
        }))
    }

    /// Comprimento atual em bytes (load SeqCst da célula do SAB).
    pub(crate) fn len_bytes(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }

    /// Páginas atuais.
    pub(crate) fn pages(&self) -> u64 {
        self.len_bytes() as u64 / PAGE_BYTES
    }

    pub(crate) fn maximum_pages(&self) -> u64 {
        self.maximum_pages
    }

    pub(crate) fn memory64(&self) -> bool {
        self.memory64
    }

    /// Base do mapeamento (nunca move).
    pub(crate) fn base_ptr(&self) -> *mut u8 {
        self.core.base
    }

    /// A célula de comprimento compartilhada com o SAB (clone do
    /// `Arc`; p/ quem precisa observar/publicar o mesmo len).
    #[allow(dead_code)] // API p/ a integração (frente 3)
    pub(crate) fn len_atomic(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.len)
    }

    /// Ponteiro cru p/ a célula de comprimento (slot do vmctx do
    /// JIT: bound compartilhado relido atomicamente a cada acesso).
    /// Válido enquanto este `SharedMemory` (ou o SAB) viver; a
    /// instância JIT segura o `Arc<SharedMemory>`.
    pub(crate) fn len_atomic_ptr(&self) -> *const AtomicUsize {
        Arc::as_ptr(&self.len)
    }

    /// Clone do SAB aliado a esta memória (p/ expor como
    /// `memory.buffer` / structured clone entre workers).
    pub(crate) fn sab(&self) -> SharedArrayBuffer {
        self.sab.clone()
    }

    /// `memory.grow`: cresce `delta_pages`, devolve páginas antigas
    /// ou `None` limpo (além do maximum, além do cap `max_bytes`
    /// desta instância, ou falha de commit). CAS monotônico:
    /// commita antes de publicar; se outra thread crescer no meio,
    /// o delta é reaplicado sobre o comprimento dela (linearização
    /// depois do grow concorrente), nunca regride.
    pub(crate) fn grow(&self, delta_pages: u64, max_bytes: usize) -> Option<u64> {
        let cap_pages = (max_bytes as u64) / PAGE_BYTES;
        let limit_pages = self.maximum_pages.min(cap_pages);
        loop {
            let old_bytes = self.len.load(Ordering::SeqCst);
            let old_pages = old_bytes as u64 / PAGE_BYTES;
            let new_pages = old_pages.checked_add(delta_pages)?;
            if new_pages > limit_pages {
                return None;
            }
            if delta_pages == 0 {
                return Some(old_pages);
            }
            let new_bytes = (new_pages * PAGE_BYTES) as usize;
            if !self.core.commit(new_bytes) {
                return None;
            }
            match self.len.compare_exchange(
                old_bytes,
                new_bytes,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Some(old_pages),
                // Grow concorrente (WASM ou JS) publicou outro
                // comprimento: recalcula sobre ele.
                Err(_) => continue,
            }
        }
    }

    /// Snapshot dos bytes atuais (comprimento lido uma vez). O
    /// conteúdo pode mudar concorrentemente (outra thread/JS) —
    /// tratar como leitura racy declarada, igual a typed array
    /// sobre SAB.
    #[allow(dead_code)] // API p/ a integração (frente 3)
    pub(crate) fn data(&self) -> &[u8] {
        let len = self.len_bytes();
        // SAFETY: base commitada até len (commit precede a
        // publicação do comprimento); len nunca regride.
        unsafe { std::slice::from_raw_parts(self.core.base, len) }
    }

    /// Futex wait i32 no offset `addr` (mesmo registry do
    /// `Atomics.wait` JS). Pré-condição do chamador: `addr`
    /// 4-alinhado e `addr+4 ≤ len_bytes()` no momento da chamada
    /// (o comprimento só cresce, então a faixa segue válida). Se o
    /// Boa ainda assim devolver `Err` (registry envenenado), o
    /// desfecho declarado é `TimedOut` — nunca panic atravessando
    /// p/ o JIT.
    pub(crate) fn wait32(
        &self,
        addr: u64,
        expected: i32,
        timeout: Option<Duration>,
    ) -> SharedWaitResult {
        let Ok(offset) = usize::try_from(addr) else {
            return SharedWaitResult::TimedOut;
        };
        self.sab
            .wait_i32(offset, expected, timeout)
            .unwrap_or(SharedWaitResult::TimedOut)
    }

    /// Futex wait i64; idem [`wait32`](Self::wait32) com
    /// alinhamento 8.
    pub(crate) fn wait64(
        &self,
        addr: u64,
        expected: i64,
        timeout: Option<Duration>,
    ) -> SharedWaitResult {
        let Ok(offset) = usize::try_from(addr) else {
            return SharedWaitResult::TimedOut;
        };
        self.sab
            .wait_i64(offset, expected, timeout)
            .unwrap_or(SharedWaitResult::TimedOut)
    }

    /// Acorda até `count` waiters no offset `addr` (WASM ou JS),
    /// devolve quantos acordaram. Pré-condição: `addr` 4-alinhado
    /// e dentro do comprimento (chamador confere; fora disso o Boa
    /// devolve 0).
    pub(crate) fn notify(&self, addr: u64, count: u64) -> u64 {
        let Ok(offset) = usize::try_from(addr) else {
            return 0;
        };
        self.sab.notify(offset, count)
    }
}

fn page_size() -> usize {
    // SAFETY: sysconf(_SC_PAGESIZE) sem efeitos colaterais.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 {
        size as usize
    } else {
        4096
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicU32};
    use std::sync::Barrier;

    const CAP: usize = 512 * 1024 * 1024;

    #[test]
    fn new_grow_maximo_e_cap() {
        let memory = SharedMemory::new(1, 2, false, CAP).expect("new");
        assert_eq!(memory.pages(), 1);
        assert_eq!(memory.len_bytes(), 65_536);
        assert_eq!(memory.maximum_pages(), 2);
        assert!(!memory.memory64());
        // SAB aliado: mesmo comprimento/maximum/base.
        let sab = memory.sab();
        assert_eq!(sab.byte_length(), 65_536);
        assert_eq!(sab.max_byte_length(), 131_072);
        assert_eq!(sab.as_ptr(), memory.base_ptr() as *const u8);
        // Grow WASM publica na célula do SAB.
        assert_eq!(memory.grow(1, CAP), Some(1));
        assert_eq!(memory.pages(), 2);
        assert_eq!(sab.byte_length(), 131_072);
        // Além do maximum: None limpo, nada muda.
        assert_eq!(memory.grow(1, CAP), None);
        assert_eq!(memory.pages(), 2);
        // Delta 0 devolve o atual.
        assert_eq!(memory.grow(0, CAP), Some(2));
        // Cap menor que o maximum barra o grow (instância com
        // limite menor importando a mesma memória).
        let small = SharedMemory::new(1, 4, false, CAP).expect("new small");
        assert_eq!(small.grow(1, 65_536), None);
        assert_eq!(small.pages(), 1);
        assert_eq!(small.grow(1, 131_072), Some(1));
    }

    #[test]
    fn grow_js_via_sab_commita_e_publica() {
        let memory = SharedMemory::new(1, 3, false, CAP).expect("new");
        let sab = memory.sab();
        // Grow pelo lado JS (grow_to = SharedArrayBuffer.grow):
        // on_grow commita, célula compartilhada publica.
        assert!(sab.grow_to(2 * 65_536));
        assert_eq!(memory.pages(), 2);
        // Byte da página nova acessível e zerado.
        assert_eq!(memory.data()[65_536], 0);
        // Shrink e além do maximum recusados sem efeito.
        assert!(!sab.grow_to(65_536));
        assert!(!sab.grow_to(4 * 65_536));
        assert_eq!(memory.pages(), 2);
        // Grow WASM depois do JS parte do comprimento JS.
        assert_eq!(memory.grow(1, CAP), Some(2));
        assert_eq!(sab.byte_length(), 3 * 65_536);
    }

    #[test]
    fn parametros_invalidos() {
        assert!(SharedMemory::new(2, 1, false, CAP).is_err());
        // Maximum acima do cap.
        assert!(SharedMemory::new(1, 2, false, 65_536).is_err());
        // 32-bit acima de 65536 páginas (cap gigante p/ isolar a
        // checagem; nenhum mmap acontece).
        assert!(SharedMemory::new(1, 65_537, false, usize::MAX).is_err());
        // memory64 aceita maximum acima de 65536 se o cap deixar —
        // aqui o cap barra antes do mmap.
        assert!(SharedMemory::new(1, 65_537, true, CAP).is_err());
        // Maximum 0 com initial 0 é válido (reserva = guard).
        let empty = SharedMemory::new(0, 0, false, CAP).expect("empty");
        assert_eq!(empty.pages(), 0);
        assert_eq!(empty.grow(1, CAP), None);
        assert_eq!(empty.sab().byte_length(), 0);
    }

    #[test]
    fn wait_notify_entre_threads_e_timeout() {
        let memory = SharedMemory::new(1, 1, false, CAP).expect("new");
        // Not-equal imediato, sem bloquear.
        assert_eq!(
            memory.wait32(0, 7, Some(Duration::from_secs(5))),
            SharedWaitResult::NotEqual
        );
        // Timeout com valor igual.
        assert_eq!(
            memory.wait32(0, 0, Some(Duration::from_millis(30))),
            SharedWaitResult::TimedOut
        );
        // Waiter bloqueia; notify repetido até acordar (notify
        // antes do enqueue acorda 0 — repetir é determinístico).
        let waiter_memory = Arc::clone(&memory);
        let barrier = Arc::new(Barrier::new(2));
        let waiter_barrier = Arc::clone(&barrier);
        let waiter = std::thread::spawn(move || {
            waiter_barrier.wait();
            waiter_memory.wait32(0, 0, Some(Duration::from_secs(10)))
        });
        barrier.wait();
        let mut woken = 0;
        while woken == 0 {
            woken = memory.notify(0, 1);
            std::thread::yield_now();
        }
        assert_eq!(woken, 1);
        assert_eq!(waiter.join().expect("waiter"), SharedWaitResult::Ok);
        // wait64 idem (offset 8).
        assert_eq!(
            memory.wait64(8, 1, Some(Duration::from_secs(5))),
            SharedWaitResult::NotEqual
        );
    }

    #[test]
    fn contador_atomico_compartilhado() {
        let memory = SharedMemory::new(1, 1, false, CAP).expect("new");
        let barrier = Arc::new(Barrier::new(3));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let memory = Arc::clone(&memory);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                // SAFETY: offset 0 dentro da página commitada.
                let counter = unsafe { AtomicU32::from_ptr(memory.base_ptr() as *mut u32) };
                for _ in 0..50_000 {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
        barrier.wait();
        for handle in handles {
            handle.join().expect("contador");
        }
        assert_eq!(
            u32::from_le_bytes(memory.data()[..4].try_into().expect("4 bytes")),
            100_000
        );
    }

    /// Bench pontual threads (2026-12-26): contador atômico solo
    /// vs 2 threads contendido e latência ping-pong wait/notify.
    /// Rodar: cargo test --release -p telegram-miniapp --lib --
    /// bench_threads --ignored --nocapture
    #[test]
    #[ignore = "bench manual"]
    fn bench_threads() {
        use std::time::Instant;
        const N: u32 = 1_000_000;
        // Solo: 1 thread, sem contenção.
        let memory = SharedMemory::new(1, 1, false, CAP).expect("new");
        let counter = unsafe { AtomicU32::from_ptr(memory.base_ptr() as *mut u32) };
        let started = Instant::now();
        for _ in 0..N {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        let solo = started.elapsed();
        assert_eq!(counter.load(Ordering::SeqCst), N);
        // Contendido: 2 threads no mesmo endereço, N/2 cada.
        let memory = SharedMemory::new(1, 1, false, CAP).expect("new");
        let barrier = Arc::new(Barrier::new(3));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let memory = Arc::clone(&memory);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let counter = unsafe { AtomicU32::from_ptr(memory.base_ptr() as *mut u32) };
                for _ in 0..N / 2 {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
        let started = Instant::now();
        barrier.wait();
        for handle in handles {
            handle.join().expect("contador");
        }
        let contended = started.elapsed();
        assert_eq!(
            u32::from_le_bytes(memory.data()[..4].try_into().expect("4 bytes")),
            N
        );
        // Ping-pong wait/notify: A espera valor ímpar em [0],
        // B incrementa e notifica; papéis alternam por paridade.
        const ROUNDS: i32 = 10_000;
        let memory = SharedMemory::new(1, 1, false, CAP).expect("new");
        let peer = Arc::clone(&memory);
        let handle = std::thread::spawn(move || {
            let cell = unsafe { AtomicI32::from_ptr(peer.base_ptr() as *mut i32) };
            for round in 0..ROUNDS {
                // Espera a vez ímpar (main escreveu 2*round+1)...
                loop {
                    let value = cell.load(Ordering::SeqCst);
                    if value == 2 * round + 1 {
                        break;
                    }
                    peer.wait32(0, value, Some(Duration::from_secs(10)));
                }
                cell.store(2 * round + 2, Ordering::SeqCst);
                peer.notify(0, 1);
            }
        });
        let cell = unsafe { AtomicI32::from_ptr(memory.base_ptr() as *mut i32) };
        let started = Instant::now();
        for round in 0..ROUNDS {
            cell.store(2 * round + 1, Ordering::SeqCst);
            memory.notify(0, 1);
            loop {
                let value = cell.load(Ordering::SeqCst);
                if value == 2 * round + 2 {
                    break;
                }
                memory.wait32(0, value, Some(Duration::from_secs(10)));
            }
        }
        let pingpong = started.elapsed();
        handle.join().expect("ping-pong");
        println!(
            "bench_threads: solo {solo:?} ({:.1} ns/add), contendido2 {contended:?} ({:.1} ns/add), pingpong {pingpong:?} ({:.1} us/round)",
            solo.as_nanos() as f64 / f64::from(N),
            contended.as_nanos() as f64 / f64::from(N),
            pingpong.as_nanos() as f64 / f64::from(ROUNDS) / 1000.0,
        );
    }
}
