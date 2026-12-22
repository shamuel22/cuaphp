<?php
ob_start(fn($b, $phase) => "[$phase:" . strtoupper($b) . ']'); echo 'one'; ob_flush(); echo 'two'; ob_clean(); echo 'three'; ob_end_flush(); echo "\n";
ob_start(null, 4); echo 'ab'; echo 'cdef'; echo 'g'; print_r(ob_get_status()['buffer_used']); ob_end_clean(); echo "\n";
ob_start(); echo 'x'; ob_start(); echo 'y'; $in = ob_get_clean(); $out = ob_get_clean(); var_dump($in, $out, ob_get_level(), ob_get_clean());
ob_start(fn() => false); echo 'kept'; ob_end_flush(); echo "\n";
ob_start(null, 0, PHP_OUTPUT_HANDLER_STDFLAGS ^ PHP_OUTPUT_HANDLER_REMOVABLE); echo 'fixed'; var_dump(ob_end_clean()); print_r(ob_list_handlers());
ob_start(); echo 'unfinished';
