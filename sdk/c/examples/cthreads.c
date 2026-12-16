/* cthreads: threads, a mutex and a condition variable from C.
 *
 * Four workers add to a shared counter under a mutex, then a producer hands
 * numbers to a consumer through a condition variable. */
#include <qlibc.h>

static q_mutex lock = Q_MUTEX_INIT;
static u64 counter;

static void *worker(void *arg) {
    int n = (int)(u64)arg;
    for (int i = 0; i < n; i++) {
        q_mutex_lock(&lock);
        counter++;
        if (i % 1000 == 0) q_yield(); /* hold the lock across a switch */
        q_mutex_unlock(&lock);
    }
    return (void *)(u64)n;
}

static q_mutex qlock = Q_MUTEX_INIT;
static q_cond qcond = Q_COND_INIT;
static int queue[64], qlen, finished;

static void *consumer(void *arg) {
    (void)arg;
    u64 sum = 0;
    q_mutex_lock(&qlock);
    for (;;) {
        while (qlen) sum += (u64)queue[--qlen];
        if (finished) break;
        q_cond_wait(&qcond, &qlock);
    }
    q_mutex_unlock(&qlock);
    return (void *)sum;
}

int main(int argc, char **argv) {
    (void)argc; (void)argv;
    q_thread *t[4];
    for (int i = 0; i < 4; i++) t[i] = q_thread_spawn(worker, (void *)10000, 32 * 1024);
    u64 joined = 0;
    for (int i = 0; i < 4; i++) if (t[i]) joined += (u64)q_thread_join(t[i]);
    printf("counter: %s %llu (joined %llu)\n", counter == 40000 ? "ok" : "BAD", counter, joined);

    q_thread *c = q_thread_spawn(consumer, NULL, 0);
    for (int i = 1; i <= 500; i++) {
        q_mutex_lock(&qlock);
        while (qlen == 64) { q_mutex_unlock(&qlock); q_yield(); q_mutex_lock(&qlock); }
        queue[qlen++] = i;
        q_cond_signal(&qcond);
        q_mutex_unlock(&qlock);
    }
    q_mutex_lock(&qlock);
    finished = 1;
    q_cond_broadcast(&qcond);
    q_mutex_unlock(&qlock);
    u64 sum = c ? (u64)q_thread_join(c) : 0;
    printf("condvar: %s %llu\n", sum == 125250 ? "ok" : "BAD", sum);
    return counter == 40000 && sum == 125250 ? 0 : 1;
}
