# RV64 user FP state (TRUSTED): f0..f31 at 0..256, fcsr at 256. The kernel
# is built without F/D, so only user code ever changes these registers.
.section .text
.option push
.option arch, +d
.global sbf_fp_save
sbf_fp_save:
.irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fsd f\n, \n*8(a0)
.endr
    frcsr t0
    sd t0, 256(a0)
    ret

.global sbf_fp_restore
sbf_fp_restore:
.irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fld f\n, \n*8(a0)
.endr
    ld t0, 256(a0)
    fscsr t0
    ret
.option pop
