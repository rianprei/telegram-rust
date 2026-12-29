// Kotlin/Wasm GC fixture: data class, list, string, lambda.
data class Point(val x: Int, val y: Int) { fun norm2(): Int = x * x + y * y }
fun fib(n: Int): Int = if (n < 2) n else fib(n - 1) + fib(n - 2)
fun main() {
    val pts = (1..100).map { Point(it, it + 1) }
    var sum = 0
    for (p in pts) sum += p.norm2()
    val joined = listOf("wasm", "gc", "kotlin").map { it.uppercase() }.joinToString("-")
    println("fib20=${fib(20)} sum=$sum joined=$joined len=${joined.length}")
}
