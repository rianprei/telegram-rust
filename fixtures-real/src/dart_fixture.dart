// Dart WasmGC fixture: classes (struct), lists (array), strings, closures.
class Point { final int x; final int y; const Point(this.x, this.y);
  int norm2() => x * x + y * y; }
int fib(int n) => n < 2 ? n : fib(n - 1) + fib(n - 2);
void main() {
  final pts = [for (var i = 1; i <= 100; i++) Point(i, i + 1)];
  var sum = 0;
  for (final p in pts) { sum += p.norm2(); }
  final words = <String>['wasm', 'gc', 'dart'];
  final joined = words.map((w) => w.toUpperCase()).join('-');
  print('fib20=${fib(20)} sum=$sum joined=$joined len=${joined.length}');
}
