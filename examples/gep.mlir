module {
  llvm.func @ptr_at(%arg0: !llvm.ptr, %arg1: i64) -> !llvm.ptr {
    %0 = llvm.getelementptr %arg0[%arg1] : (!llvm.ptr, i64) -> !llvm.ptr, i32
    llvm.return %0 : !llvm.ptr
  }
}
