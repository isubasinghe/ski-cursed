int sum(int *xs, int n) {
  int acc = 0;
  for (int i = 0; i < n; i++) {
    acc += xs[i];
  }
  return acc;
}
