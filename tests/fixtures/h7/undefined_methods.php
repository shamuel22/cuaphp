<?php // undefined methods called statically or on closures, generators, and exceptions.
foreach([fn()=>DateTime::bogus(),fn()=>PDO::bogus(),fn()=>ArrayObject::bogus(),fn()=>Closure::bogus()] as $f) try{ var_dump($f()); }catch(Error $e){ echo $e->getMessage(),"\n"; }
$c=function(){}; try{ $c->bogus(); }catch(Error $e){ echo $e->getMessage(),"\n"; } $g=(function(){yield 1;})(); try{ $g->bogus(); }catch(Error $e){ echo $e->getMessage(),"\n"; } try{ (new Exception)->bogus(); }catch(Error $e){ echo $e->getMessage(),"\n"; } try{ $n=null; $n->x(); }catch(Error $e){ echo $e->getMessage(),"\n"; }
