<?php // self, parent, and static are resolved in type errors.
 class Q{} class R{ function a():self{return new Q;} function b(self $x){} } class R2 extends R{ function c():parent{return new Q;} function d():?static{return new Q;}}
foreach([fn()=>(new R)->a(),fn()=>(new R2)->b(new Q),fn()=>(new R2)->c(),fn()=>(new R2)->d()] as $f) try{$f();}catch(TypeError $e){echo $e->getMessage(),"\n";}
