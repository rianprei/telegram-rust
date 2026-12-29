#include <pthread.h>
#include <stdio.h>
#include <emscripten.h>
static pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
static long counter = 0;
static __thread int tls_val = 7;
static void* worker(void* arg){
  long n = (long)arg;
  tls_val += (int)n;
  for(int i=0;i<25000;i++){ pthread_mutex_lock(&m); counter++; pthread_mutex_unlock(&m); }
  return (void*)(long)tls_val;
}
EMSCRIPTEN_KEEPALIVE int run_pthread_fixture(void){
  pthread_t t[4]; void* ret[4]; long tls_sum=0;
  for(long i=0;i<4;i++){ int rc=pthread_create(&t[i],0,worker,(void*)(i+1)); if(rc) return -1000-i; }
  for(int i=0;i<4;i++){ int rc=pthread_join(t[i],&ret[i]); if(rc) return -2000-i; tls_sum+=(long)ret[i]; }
  printf("counter=%ld tls_sum=%ld\n", counter, tls_sum);
  return (int)counter; /* expect 100000, tls 8+9+10+11=38 */
}
EMSCRIPTEN_KEEPALIVE int fib(int n){ return n<2?n:fib(n-1)+fib(n-2); }
int main(void){ printf("main ready\n"); return 0; }
