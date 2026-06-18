define ptr @elt(ptr %base, i64 %i) {
entry:
  %p = getelementptr inbounds [4 x i32], ptr %base, i64 0, i64 %i
  ret ptr %p
}
