// Fixture pthread Emscripten-equivalente (Fase 2, 2026-12-26).
// Sem emcc nesta VM: clang/wasm-ld reais + mini-libc no modulo.
// Cobre: imports env.* de um build -pthread padrao ausentes no
// importObject (host fornece), memoria shared importada, tabela
// indireta importada criada via JS, __stack_pointer/__tls_base/
// __tls_size/__wasm_init_tls reais do linker, struct pthread no
// layout declarado, mutex/condvar sobre futex, TLS __thread,
// proxy de import JS de pthread p/ main, detach/self, cancel
// cooperativo, exit, deadline de thread hostil/bloqueada.
// NAO cobre (build emcc real adicionaria): musl completa,
// mailbox C real e proxying DOM/JS do glue, offsets TLS/mailbox
// conferidos contra emcc, FS/embind/dlopen/PROXY_TO_PTHREAD/
// Asyncify, excecoes C++ em thread, pool de Workers do glue.
// Regenerar:
//   clang --target=wasm32 -O2 -matomics -mbulk-memory \
//     -mmutable-globals -pthread -nostdlib -Wl,--shared-memory \
//     -Wl,--max-memory=67108864 -Wl,--export-all -Wl,--no-entry \
//     -Wl,--import-memory -Wl,--import-table \
//     -Wl,--allow-undefined -o pthread_fixture.wasm pthread_fixture.c
// Fixture pthread Emscripten-equivalente (Fase 2): mini-libc no
// modulo, imports env.* iguais aos de um build -pthread padrao.
typedef unsigned int u32;
typedef int i32;
#define NULL ((void*)0)

// Imports host (ausentes no importObject dos testes).
extern int __pthread_create_js(void* thread, void* attr, int start, void* arg);
extern void _emscripten_init_main_thread_js(void);
extern void _emscripten_thread_mailbox_await(void* thread);
extern void _emscripten_notify_mailbox_postmessage(void* thread);
extern int _emscripten_receive_on_main_thread_js(int a, int b, int c);
extern void _emscripten_thread_set_strongref(void* thread);
extern int __emscripten_atomic_wait_u32(int* addr, int val, double timeout_ms);
extern int __emscripten_atomic_notify(int* addr, int count);
extern int __emscripten_thread_supports_atomics(void);
extern int __emscripten_thread_is_main_browser_thread(void);
extern void __emscripten_runtime_keepalive_push(void);
extern void __emscripten_runtime_keepalive_pop(void);
extern void __emscripten_check_mailbox(void);
extern void emscripten_thread_sleep(double ms);
extern int host_add(int a, int b); // import JS: proxy de pthread p/ main
extern int __pthread_join(void* thread, void** retval); // host join
extern int __pthread_cancel(void* thread); // host cancel cooperativo
extern void pthread_exit(void* result); // host exit

// Struct pthread: layout declarado (musl/Emscripten wasm32).
struct pthread {
  struct pthread* self;   // 0
  int pad1[6];            // 4..28
  int tid;                // 28
  int errno_val;          // 32
  int detach_state;       // 36
  int pad2[4];            // 40..56
  void* stack;            // 56 topo
  int stack_size;         // 60
  int pad3[13];           // 64..116
  void* tls;              // 116
  int pad4[13];           // 120..172
  int join_state;         // 172: 0 rodando, 1 terminou
  int join_result;        // 176
  int detached;           // 180
};
_Static_assert(sizeof(struct pthread) == 184, "layout");

// Regioes estaticas p/ blocos de thread (sem malloc).
#define MAX_THREADS 40
#define STACK_BYTES (64 * 1024)
static unsigned char thread_blocks[MAX_THREADS][256 + 4096 + STACK_BYTES]
  __attribute__((aligned(16)));
static int next_block;
static int block_lock;
static struct pthread main_thread_block;
static _Thread_local int tls_counter = 41;
static _Thread_local int tls_bss;

static int atomic_load(int* p) { return __atomic_load_n(p, __ATOMIC_SEQ_CST); }
static void atomic_store(int* p, int v) { __atomic_store_n(p, v, __ATOMIC_SEQ_CST); }
static int atomic_add(int* p, int v) { return __atomic_fetch_add(p, v, __ATOMIC_SEQ_CST); }

static _Thread_local struct pthread* current;
static void lock_word(int* p) {
  while (__atomic_exchange_n(p, 1, __ATOMIC_ACQUIRE)) {
    if (!current) {
      // Main nao bloqueia em futex: spin processando mailbox
      // (equivalente ao busy-wait do Emscripten na main).
      __emscripten_check_mailbox();
    } else {
      __builtin_wasm_memory_atomic_wait32(p, 1, -1);
    }
  }
}
static void unlock_word(int* p) {
  __atomic_store_n(p, 0, __ATOMIC_RELEASE);
  __builtin_wasm_memory_atomic_notify(p, 1);
}

void* pthread_self(void);
int pthread_join(void* thread, void** retval);
int pthread_detach(void* thread);

// __emscripten_thread_init chamado pelo host na entrada da thread.
void __emscripten_thread_init(void* ptr, int is_main, int is_runtime,
                             int can_block, int a, int b) {
  (void)is_main; (void)is_runtime; (void)can_block; (void)a; (void)b;
  current = (struct pthread*)ptr;
  _emscripten_thread_mailbox_await(ptr);
}
void* pthread_self(void) {
  return current ? (void*)current : (void*)&main_thread_block;
}

// Wrapper de entrada: roda a start routine e publica join_state.
typedef void* (*start_fn)(void*);
struct start_ctx { start_fn fn; void* arg; struct pthread* self; };
static void* thread_entry(void* raw) {
  struct start_ctx* ctx = (struct start_ctx*)raw;
  void* result = ctx->fn(ctx->arg);
  atomic_store(&ctx->self->join_result, (int)result);
  atomic_store(&ctx->self->join_state, 1);
  __builtin_wasm_memory_atomic_notify(&ctx->self->join_state, 2147483647);
  return result;
}

int pthread_create(void** out, void* attr, start_fn fn, void* arg) {
  (void)attr;
  lock_word(&block_lock);
  int index = next_block++;
  unlock_word(&block_lock);
  if (index >= MAX_THREADS) return 6; // EAGAIN
  unsigned char* block = thread_blocks[index];
  struct pthread* thread = (struct pthread*)block;
  for (int i = 0; i < (int)sizeof(struct pthread); i++)
    ((unsigned char*)thread)[i] = 0;
  thread->self = thread;
  thread->tls = block + 256;
  thread->stack = block + 256 + 4096 + STACK_BYTES;
  thread->stack_size = STACK_BYTES;
  struct start_ctx* ctx = (struct start_ctx*)(block + 256 + 2048);
  ctx->fn = fn; ctx->arg = arg; ctx->self = thread;
  // Indice da tabela indireta: clang gera funcref via tabela;
  // (int)thread_entry e o indice com --import-table? Nao: com
  // tabela definida, cast de funcao = indice na tabela.
  int rc = __pthread_create_js(thread, attr, (int)thread_entry, ctx);
  if (rc == 0 && out) *out = thread;
  return rc;
}

int pthread_join(void* raw, void** retval) {
  struct pthread* thread = (struct pthread*)raw;
  if (thread == pthread_self()) return 16; // EDEADLK
  if (atomic_load(&thread->detached)) return 28; // EINVAL
  while (atomic_load(&thread->join_state) == 0) {
    if (!current) {
      __emscripten_check_mailbox();
      emscripten_thread_sleep(1);
    } else {
      __builtin_wasm_memory_atomic_wait32(&thread->join_state, 0, -1);
    }
  }
  if (retval) *retval = (void*)atomic_load(&thread->join_result);
  return 0;
}

int pthread_detach(void* raw) {
  struct pthread* thread = (struct pthread*)raw;
  atomic_store(&thread->detached, 1);
  thread->detach_state = 1;
  return 0;
}

// ---- Cenarios exportados p/ os testes ----
static int shared_counter;
static int mutex_word;
static void* counter_worker(void* arg) {
  int n = (int)arg;
  for (int i = 0; i < n; i++) {
    lock_word(&mutex_word);
    shared_counter++;
    unlock_word(&mutex_word);
  }
  tls_counter += 1;
  tls_bss = n;
  return (void*)(tls_counter * 1000 + tls_bss);
}
__attribute__((export_name("test_counter")))
int test_counter(int threads, int per_thread) {
  shared_counter = 0;
  void* handles[16];
  for (int i = 0; i < threads; i++) {
    int rc = pthread_create(&handles[i], NULL, counter_worker, (void*)per_thread);
    if (rc != 0) return -rc;
  }
  int tls_sum = 0;
  for (int i = 0; i < threads; i++) {
    void* result = NULL;
    int rc = pthread_join(handles[i], &result);
    if (rc != 0) return -100 - rc;
    tls_sum += (int)result;
  }
  // tls_counter comeca 41 em cada thread (+1 = 42), tls_bss = per_thread.
  if (tls_sum != threads * (42 * 1000 + per_thread)) return -200;
  if (tls_counter != 41) return -201; // TLS da main intacto
  return shared_counter;
}

static int cond_value;
static int cond_ready;
static int cond_lock;
static void* producer(void* arg) {
  (void)arg;
  emscripten_thread_sleep(5);
  lock_word(&cond_lock);
  cond_value = 777;
  atomic_store(&cond_ready, 1);
  unlock_word(&cond_lock);
  __builtin_wasm_memory_atomic_notify(&cond_ready, 2147483647);
  return (void*)1;
}
__attribute__((export_name("test_condvar")))
int test_condvar(void) {
  cond_value = 0; cond_ready = 0;
  void* handle;
  int rc = pthread_create(&handle, NULL, producer, NULL);
  if (rc != 0) return -rc;
  while (atomic_load(&cond_ready) == 0) {
    __emscripten_check_mailbox();
    emscripten_thread_sleep(1);
  }
  void* result;
  pthread_join(handle, &result);
  return cond_value;
}

static void* proxy_worker(void* arg) {
  int v = host_add((int)arg, 1); // JS na main via proxy
  return (void*)v;
}
__attribute__((export_name("test_proxy")))
int test_proxy(int value) {
  void* handle;
  int rc = pthread_create(&handle, NULL, proxy_worker, (void*)value);
  if (rc != 0) return -rc;
  void* result;
  rc = pthread_join(handle, &result);
  if (rc != 0) return -100 - rc;
  return (int)result;
}

static int parallel_slots[8];
static void* parallel_worker(void* arg) {
  int index = (int)arg;
  // Trabalho real em paralelo + stack propria (recursao).
  volatile int buf[256];
  for (int i = 0; i < 256; i++) buf[i] = index * 1000 + i;
  int sum = 0;
  for (int i = 0; i < 200000; i++) sum += i % 7;
  parallel_slots[index] = buf[255] + sum;
  return (void*)(index + 1);
}
__attribute__((export_name("test_parallel")))
int test_parallel(int threads) {
  void* handles[8];
  for (int i = 0; i < threads; i++) {
    int rc = pthread_create(&handles[i], NULL, parallel_worker, (void*)i);
    if (rc != 0) return -rc;
  }
  int total = 0;
  for (int i = 0; i < threads; i++) {
    void* result;
    pthread_join(handles[i], &result);
    total += (int)result + parallel_slots[i];
  }
  return total;
}

static void* exit_worker(void* arg) {
  (void)arg;
  return (void*)55;
}
__attribute__((export_name("test_detach_self")))
int test_detach_self(void) {
  if (pthread_self() != (void*)&main_thread_block) return -1;
  if (!__emscripten_thread_supports_atomics()) return -2;
  if (!__emscripten_thread_is_main_browser_thread()) return -3;
  void* handle;
  int rc = pthread_create(&handle, NULL, exit_worker, NULL);
  if (rc != 0) return -rc;
  rc = pthread_detach(handle);
  if (rc != 0) return -10 - rc;
  rc = pthread_join(handle, NULL);
  if (rc != 28) return -20 - rc; // join detached = EINVAL
  emscripten_thread_sleep(50);
  return 1;
}

static void* global_hostile;
static void* hostile_worker(void* arg) {
  (void)arg;
  volatile int x = 0;
  for (;;) x++;
  return NULL;
}
__attribute__((export_name("test_hostile_spawn")))
int test_hostile_spawn(void) {
  void* handle;
  int rc = pthread_create(&handle, NULL, hostile_worker, NULL);
  if (rc != 0) return -rc;
  global_hostile = handle;
  return 1;
}
__attribute__((export_name("test_hostile_join")))
int test_hostile_join(void) {
  void* result = NULL;
  int rc = __pthread_join(global_hostile, &result);
  if (rc != 0) return -rc;
  return (int)result; // PTHREAD_CANCELED = -1 apos deadline
}
__attribute__((export_name("test_cancel")))
int test_cancel(void) {
  int rc = __pthread_cancel(global_hostile);
  if (rc != 0) return -rc;
  void* result = NULL;
  rc = __pthread_join(global_hostile, &result);
  if (rc != 0) return -100 - rc;
  return (int)result;
}
static void* exit_via_import(void* arg) {
  (void)arg;
  pthread_exit((void*)55);
  return (void*)0;
}
__attribute__((export_name("test_exit")))
int test_exit(void) {
  void* handle;
  int rc = pthread_create(&handle, NULL, exit_via_import, NULL);
  if (rc != 0) return -rc;
  void* result = NULL;
  rc = __pthread_join(handle, &result);
  if (rc != 0) return -100 - rc;
  return (int)result;
}

static int futex_word;
static void* futex_worker(void* arg) {
  (void)arg;
  __builtin_wasm_memory_atomic_wait32(&futex_word, 0, -1);
  return (void*)9;
}
__attribute__((export_name("test_futex_spawn")))
int test_futex_spawn(void) {
  futex_word = 0;
  void* handle;
  int rc = pthread_create(&handle, NULL, futex_worker, NULL);
  if (rc != 0) return -rc;
  global_hostile = handle;
  return 1;
}

__attribute__((export_name("test_mailbox")))
int test_mailbox(void) {
  __emscripten_runtime_keepalive_push();
  _emscripten_notify_mailbox_postmessage(&main_thread_block);
  int rc = _emscripten_receive_on_main_thread_js(0, 0, 0);
  __emscripten_check_mailbox();
  _emscripten_thread_set_strongref(&main_thread_block);
  __emscripten_runtime_keepalive_pop();
  return rc == 0 ? 1 : -1;
}

__attribute__((export_name("test_atomic_wait_import")))
int test_atomic_wait_import(void) {
  static int word;
  word = 5;
  int not_equal = __emscripten_atomic_wait_u32(&word, 0, 10);
  int timed_out = __emscripten_atomic_wait_u32(&word, 5, 20);
  int notified = __emscripten_atomic_notify(&word, 1);
  return not_equal * 100 + timed_out * 10 + notified;
}

__attribute__((export_name("init_main")))
void init_main(void) {
  main_thread_block.self = &main_thread_block;
  _emscripten_init_main_thread_js();
}
